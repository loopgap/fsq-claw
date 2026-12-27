//! Configuration types and loading

use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_CONFIG_TRANSACTION: AtomicU64 = AtomicU64::new(1);

use crate::constants::{
    DEFAULT_AGENT_NAME, DEFAULT_ALLOWED_COMMANDS, DEFAULT_BLOCKED_COMMANDS, DEFAULT_BLOCKED_PATHS,
    DEFAULT_LOGS_DIR, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_TOKENS, DEFAULT_MEMORY_BACKEND,
    DEFAULT_MEMORY_DIR, DEFAULT_MEMORY_PATH, DEFAULT_MODEL, DEFAULT_TEMP_DIR, DEFAULT_TEMPERATURE,
    DEFAULT_WORKSPACE_ROOT, EMBEDDED_DEFAULT_TEMPERATURE, EMBEDDED_HTTP_TIMEOUT_SECS,
    EMBEDDED_MAX_MEMORY_ENTRIES, EMBEDDED_MAX_RESPONSE_SIZE_BYTES, EMBEDDED_MAX_TOKENS,
    OLLAMA_DEFAULT_URL,
};
use claw_api::{RobotAssuranceMode, RobotProtocolMode};

/// Main configuration structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Runtime admission and durable projection retention limits.
    #[serde(default)]
    pub runtime: RuntimeConfig,
    pub agent: AgentConfig,
    pub providers: ProvidersConfig,
    pub memory: MemoryConfig,
    pub security: SecurityConfig,
    #[serde(default)]
    pub tools: ToolsConfig,
    /// Optional data-only extensions loaded by the shared runtime.
    #[serde(default)]
    pub extensions: ExtensionsConfig,
    /// Optional robot transport and physical safety limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robot: Option<RobotConfig>,
    pub workspace: WorkspaceConfig,
    /// TUI display and interaction settings
    #[serde(default)]
    pub tui: TuiConfig,
    /// Desktop GUI-only presentation settings.
    #[serde(default)]
    pub gui: GuiConfig,
}

/// Runtime-wide capacity and retention limits.  Capacity is read at startup;
/// retention values may be activated for subsequent maintenance passes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// Shared admission and per-request budgets (restart-required).
    #[serde(default)]
    pub resources: crate::budget::ResourceLimits,
    /// Maximum number of non-terminal durable requests (restart-required).
    #[serde(default = "default_max_outstanding_runs")]
    pub max_outstanding_runs: usize,
    /// Number of days to retain terminal request tombstones.
    #[serde(default = "default_terminal_retention_days")]
    pub terminal_retention_days: u32,
    /// Maximum number of terminal request tombstones to retain.
    #[serde(default = "default_max_terminal_requests")]
    pub max_terminal_requests: usize,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            resources: crate::budget::ResourceLimits::default(),
            max_outstanding_runs: default_max_outstanding_runs(),
            terminal_retention_days: default_terminal_retention_days(),
            max_terminal_requests: default_max_terminal_requests(),
        }
    }
}

/// Agent configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub name: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub system_prompt: Option<String>,
    /// Top-p sampling (0.0-1.0, default 1.0)
    #[serde(default = "default_top_p")]
    pub top_p: f32,
    /// Frequency penalty (-2.0 to 2.0, default 0.0)
    #[serde(default)]
    pub frequency_penalty: f32,
    /// Presence penalty (-2.0 to 2.0, default 0.0)
    #[serde(default)]
    pub presence_penalty: f32,
    /// Maximum context window in tokens (0 = provider default)
    #[serde(default)]
    pub context_window: u32,
    /// Stop sequences
    #[serde(default)]
    pub stop_sequences: Vec<String>,
    /// Request timeout in seconds (0 = no timeout)
    #[serde(default = "default_request_timeout")]
    pub request_timeout_secs: u64,
    /// Max retry attempts on failure
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// Maximum number of runs admitted concurrently by the runtime.
    /// This is a startup capacity and changes require a restart.
    #[serde(default = "default_max_concurrent_runs")]
    pub max_concurrent_runs: usize,
    /// Enable streaming responses
    #[serde(default = "default_true")]
    pub stream: bool,
    /// Skill catalog projection for later runtime leases.
    #[serde(default)]
    pub skill_guidance: claw_api::skill::SkillGuidance,
}

/// Providers configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProvidersConfig {
    pub anthropic: Option<ProviderConfig>,
    pub openai: Option<ProviderConfig>,
    pub ollama: Option<OllamaProviderConfig>,
    /// Google Gemini
    #[serde(default)]
    pub google: Option<ProviderConfig>,
    /// Azure OpenAI (uses OpenAI-compatible API with custom base_url)
    #[serde(default)]
    pub azure: Option<ProviderConfig>,
    /// Groq (uses OpenAI-compatible API)
    #[serde(default)]
    pub groq: Option<ProviderConfig>,
    /// DeepSeek (uses OpenAI-compatible API)
    #[serde(default)]
    pub deepseek: Option<ProviderConfig>,
    /// Together AI (uses OpenAI-compatible API)
    #[serde(default)]
    pub together: Option<ProviderConfig>,
    /// Fireworks AI (uses OpenAI-compatible API)
    #[serde(default)]
    pub fireworks: Option<ProviderConfig>,
    /// Custom providers (user-defined, OpenAI-compatible API)
    #[serde(default)]
    pub custom: Vec<CustomProviderConfig>,
}

/// Ollama has two wire protocols.  Keeping this type separate preserves the
/// historical native default when `api_format` is absent while allowing an
/// explicit OpenAI-compatible endpoint without ambiguity.
#[derive(Clone, Serialize, Deserialize)]
pub struct OllamaProviderConfig {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: String,
    pub enabled: bool,
    #[serde(default = "default_ollama_api_format")]
    pub api_format: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

impl std::fmt::Debug for OllamaProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaProviderConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("enabled", &self.enabled)
            .field("api_format", &self.api_format)
            .field("display_name", &self.display_name)
            .finish()
    }
}

/// Single provider configuration
///
/// # Security
///
/// The `Debug` implementation redacts `api_key` to prevent credential leakage
/// in logs, error messages, or TUI debug views. Only the presence (`Some`/`None`)
/// is shown, never the actual key value.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
    pub model: String,
    pub enabled: bool,
    /// API format: "openai" (Chat Completions, default), "openai-responses",
    /// or "anthropic". Google has no provider factory route yet.
    #[serde(default = "default_api_format")]
    pub api_format: String,
    /// Optional display name override
    #[serde(default)]
    pub display_name: Option<String>,
}

impl std::fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("enabled", &self.enabled)
            .field("api_format", &self.api_format)
            .field("display_name", &self.display_name)
            .finish()
    }
}

/// Custom provider configuration (user-defined)
///
/// # Security
///
/// The `Debug` implementation redacts `api_key` to prevent credential leakage.
#[derive(Clone, Serialize, Deserialize)]
pub struct CustomProviderConfig {
    /// Unique identifier (e.g., "my-llm")
    pub name: String,
    /// Display name (e.g., "My Custom LLM")
    pub display_name: String,
    /// API base URL (required)
    pub base_url: String,
    /// API key (optional for local models)
    pub api_key: Option<String>,
    /// Default model name
    pub model: String,
    /// API format: "openai" (Chat Completions, default), "openai-responses",
    /// or "anthropic". Google has no provider factory route yet.
    #[serde(default = "default_api_format")]
    pub api_format: String,
    /// Whether this provider is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Known models for this provider (optional, for wizard)
    #[serde(default)]
    pub models: Vec<String>,
}

impl std::fmt::Debug for CustomProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomProviderConfig")
            .field("name", &self.name)
            .field("display_name", &self.display_name)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .field("api_format", &self.api_format)
            .field("enabled", &self.enabled)
            .field("models", &self.models)
            .finish()
    }
}

/// TUI display and interaction configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TuiConfig {
    /// Color theme name: "dark", "light", "high_contrast", "tokyo_night", "dracula", "catppuccin_mocha"
    #[serde(default = "default_tui_theme")]
    pub theme: String,
    /// Show sidebar on startup
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,
    /// Sidebar width percentage (10-40)
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u16,
    /// Header height in lines
    #[serde(default = "default_header_height")]
    pub header_height: u16,
    /// Show welcome screen on startup
    #[serde(default = "default_true")]
    pub show_welcome: bool,
    /// Enable mouse support
    #[serde(default = "default_true")]
    pub mouse_enabled: bool,
    /// Split pane mode on startup: "single", "vertical", "horizontal", "grid"
    #[serde(default = "default_split_mode")]
    pub split_mode: String,
    /// Default active panel on startup: "chat", "tools", "memory", "logs", "files"
    #[serde(default = "default_active_panel")]
    pub active_panel: String,
    /// Event loop tick rate in milliseconds (16-200)
    #[serde(default = "default_tick_rate_ms")]
    pub tick_rate_ms: u64,
    /// Show line numbers in code blocks
    #[serde(default = "default_true")]
    pub code_line_numbers: bool,
    /// Word wrap in chat messages
    #[serde(default = "default_true")]
    pub word_wrap: bool,
    /// Max chat history lines to render (0 = unlimited)
    #[serde(default)]
    pub max_chat_lines: usize,
    /// Enable smooth scrolling animation
    #[serde(default = "default_true")]
    pub smooth_scroll: bool,
    /// Show timestamps in chat messages
    #[serde(default)]
    pub show_timestamps: bool,
    /// Compact mode: reduce padding and spacing
    #[serde(default)]
    pub compact_mode: bool,
    /// Notification sound on task completion (if terminal supports it)
    #[serde(default)]
    pub notification_sound: bool,
    /// Custom keybindings override (key -> action)
    #[serde(default)]
    pub keybindings: std::collections::HashMap<String, String>,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            theme: default_tui_theme(),
            sidebar_visible: true,
            sidebar_width: 20,
            header_height: 3,
            show_welcome: true,
            mouse_enabled: true,
            split_mode: default_split_mode(),
            active_panel: default_active_panel(),
            tick_rate_ms: 50,
            code_line_numbers: true,
            word_wrap: true,
            max_chat_lines: 0,
            smooth_scroll: true,
            show_timestamps: false,
            compact_mode: false,
            notification_sound: false,
            keybindings: std::collections::HashMap::new(),
        }
    }
}

/// Desktop GUI presentation settings that do not apply to terminal clients.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuiConfig {
    /// Base font size in pixels (10-24).
    #[serde(default = "default_gui_font_size")]
    pub font_size: u16,
    /// Navigation sidebar width in pixels (200-400).
    #[serde(default = "default_gui_sidebar_width")]
    pub sidebar_width: u16,
    /// UI locale: `"en"` or `"zh-CN"`. Defaults to `"en"`.
    #[serde(default = "default_gui_locale")]
    pub locale: String,
    /// Appearance theme: `"light"`, `"dark"`, or `"system"` (follow the OS
    /// appearance). Aligned with the TUI `theme` preference.
    #[serde(default = "default_gui_theme")]
    pub theme: String,
    /// Show timestamps in chat messages.
    #[serde(default)]
    pub show_timestamps: bool,
    /// Compact mode: reduce padding and spacing.
    #[serde(default)]
    pub compact_mode: bool,
}

impl Default for GuiConfig {
    fn default() -> Self {
        Self {
            font_size: default_gui_font_size(),
            sidebar_width: default_gui_sidebar_width(),
            locale: default_gui_locale(),
            theme: default_gui_theme(),
            show_timestamps: false,
            compact_mode: false,
        }
    }
}

/// Strict, sparse configuration mutation persisted as a layer overlay.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeConfigPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentConfigPatch>,
    /// Robot envelope values are parsed as a sparse patch for forward
    /// compatibility, but cannot be hot-applied while the robot runtime is a
    /// startup-owned device session.  `apply_to` rejects this field so a
    /// persisted layer can never claim that an active lease was updated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub robot: Option<RobotConfigPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui: Option<TuiConfigPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gui: Option<GuiConfigPatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceConfigPatch>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct RuntimeConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_outstanding_runs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_retention_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_terminal_requests: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_guidance: Option<claw_api::skill::SkillGuidance>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_timeout_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Maximum concurrently admitted runs; changes require a runtime restart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_runs: Option<usize>,
}

/// Sparse numeric robot-envelope patch schema.  Robot assurance and protocol
/// mode are deliberately absent: both are restart-required and must not be
/// changed through a live configuration patch.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct RobotConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_acceleration_mm_s2: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_deceleration_mm_s2: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_jerk_mm_s3: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_clearance_mm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_margin_mm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_telemetry_age_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_device_timestamp_age_ms: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_timestamps: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_mode: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GuiConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_timestamps: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_mode: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfigPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed_roots: Option<Vec<PathBuf>>,
}

/// Standard global/project configuration layers for one working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigLayerPaths {
    pub global: PathBuf,
    pub local: PathBuf,
}

impl ConfigLayerPaths {
    /// Write the active project layer when it exists; otherwise keep user
    /// preferences in the global layer instead of creating project state.
    #[must_use]
    pub fn write_target(&self) -> &Path {
        if config_layer_exists(&self.local) {
            &self.local
        } else {
            &self.global
        }
    }
}

impl ConfigPatch {
    /// Validate and apply this sparse patch to an already merged configuration.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported themes or out-of-range GUI/model values.
    pub fn apply_to(&self, config: &mut Config) -> claw_api::Result<()> {
        if self.robot.is_some() {
            return Err(claw_api::ClawError::Config(
                "robot envelope changes require a restart; live patch is unsupported".to_string(),
            ));
        }
        if let Some(runtime) = &self.runtime {
            if let Some(value) = runtime.max_outstanding_runs {
                if value == 0 {
                    return Err(claw_api::ClawError::Config(
                        "runtime.max_outstanding_runs must be greater than zero".to_string(),
                    ));
                }
                config.runtime.max_outstanding_runs = value;
            }
            if let Some(value) = runtime.terminal_retention_days {
                config.runtime.terminal_retention_days = value;
            }
            if let Some(value) = runtime.max_terminal_requests {
                if value == 0 {
                    return Err(claw_api::ClawError::Config(
                        "runtime.max_terminal_requests must be greater than zero".to_string(),
                    ));
                }
                config.runtime.max_terminal_requests = value;
            }
        }
        if let Some(agent) = &self.agent {
            if let Some(model) = &agent.model {
                let model = model.trim();
                if model.is_empty() || model.len() > 256 {
                    return Err(claw_api::ClawError::Config(
                        "model identifier must contain 1-256 bytes".to_string(),
                    ));
                }
                config.agent.model = model.to_string();
            }
            if let Some(stream) = agent.stream {
                config.agent.stream = stream;
            }
            if let Some(guidance) = agent.skill_guidance {
                config.agent.skill_guidance = guidance;
            }
            if let Some(top_p) = agent.top_p {
                config.agent.top_p = top_p;
            }
            if let Some(frequency_penalty) = agent.frequency_penalty {
                config.agent.frequency_penalty = frequency_penalty;
            }
            if let Some(presence_penalty) = agent.presence_penalty {
                config.agent.presence_penalty = presence_penalty;
            }
            if let Some(stop_sequences) = &agent.stop_sequences {
                config.agent.stop_sequences.clone_from(stop_sequences);
            }
            if let Some(request_timeout_secs) = agent.request_timeout_secs {
                config.agent.request_timeout_secs = request_timeout_secs;
            }
            if let Some(max_retries) = agent.max_retries {
                config.agent.max_retries = max_retries;
            }
            if let Some(max_concurrent_runs) = agent.max_concurrent_runs {
                config.agent.max_concurrent_runs = max_concurrent_runs;
            }
            validate_agent_config(&config.agent)?;
        }
        if let Some(tui) = &self.tui {
            if let Some(theme) = &tui.theme {
                let theme = theme.trim();
                if !matches!(
                    theme,
                    "dark"
                        | "light"
                        | "high_contrast"
                        | "tokyo_night"
                        | "dracula"
                        | "catppuccin_mocha"
                ) {
                    return Err(claw_api::ClawError::Config(format!(
                        "unsupported theme '{theme}'"
                    )));
                }
                config.tui.theme = theme.to_string();
            }
            if let Some(show_timestamps) = tui.show_timestamps {
                config.tui.show_timestamps = show_timestamps;
            }
            if let Some(compact_mode) = tui.compact_mode {
                config.tui.compact_mode = compact_mode;
            }
        }
        if let Some(gui) = &self.gui {
            if let Some(font_size) = gui.font_size {
                if !(10..=24).contains(&font_size) {
                    return Err(claw_api::ClawError::Config(
                        "GUI font size must be between 10 and 24 pixels".to_string(),
                    ));
                }
                config.gui.font_size = font_size;
            }
            if let Some(sidebar_width) = gui.sidebar_width {
                if !(200..=400).contains(&sidebar_width) {
                    return Err(claw_api::ClawError::Config(
                        "GUI sidebar width must be between 200 and 400 pixels".to_string(),
                    ));
                }
                config.gui.sidebar_width = sidebar_width;
            }
            if let Some(locale) = gui.locale.as_deref().map(str::trim) {
                if !matches!(locale, "en" | "zh-CN") {
                    return Err(claw_api::ClawError::Config(
                        "GUI locale must be \"en\" or \"zh-CN\"".to_string(),
                    ));
                }
                config.gui.locale = locale.to_string();
            }
            if let Some(theme) = gui.theme.as_deref().map(str::trim) {
                if !matches!(theme, "light" | "dark" | "system") {
                    return Err(claw_api::ClawError::Config(
                        "GUI theme must be \"light\", \"dark\", or \"system\"".to_string(),
                    ));
                }
                config.gui.theme = theme.to_string();
            }
            if let Some(show_timestamps) = gui.show_timestamps {
                config.gui.show_timestamps = show_timestamps;
            }
            if let Some(compact_mode) = gui.compact_mode {
                config.gui.compact_mode = compact_mode;
            }
        }
        if let Some(workspace) = &self.workspace {
            let root_changed = workspace.root.is_some();
            if workspace.root.is_some() || workspace.managed_roots.is_some() {
                config.workspace.root = normalize_workspace_path(&config.workspace.root)?;
            }
            if let Some(root) = &workspace.root {
                config.workspace.root = normalize_workspace_path(root)?;
            }
            if let Some(roots) = &workspace.managed_roots {
                if roots.len() > 32 {
                    return Err(claw_api::ClawError::Config(
                        "workspace can manage at most 32 roots".to_string(),
                    ));
                }
                let mut normalized = Vec::with_capacity(roots.len());
                for root in roots {
                    let root = normalize_workspace_path(root)?;
                    if !normalized.iter().any(|candidate| candidate == &root) {
                        normalized.push(root);
                    }
                }
                config.workspace.managed_roots = normalized;
            }
            if root_changed
                && workspace.managed_roots.is_none()
                && !config
                    .workspace
                    .managed_roots
                    .iter()
                    .any(|root| root == &config.workspace.root)
            {
                config
                    .workspace
                    .managed_roots
                    .push(config.workspace.root.clone());
            }
            if config.workspace.managed_roots.is_empty() {
                config
                    .workspace
                    .managed_roots
                    .push(config.workspace.root.clone());
            }
            if !config
                .workspace
                .managed_roots
                .iter()
                .any(|root| root == &config.workspace.root)
            {
                return Err(claw_api::ClawError::Config(
                    "active workspace root must be one of managed_roots".to_string(),
                ));
            }
        }
        Ok(())
    }
}

fn normalize_workspace_path(path: &Path) -> claw_api::Result<PathBuf> {
    let candidate = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                claw_api::ClawError::Config(format!("resolve workspace root: {error}"))
            })?
            .join(path)
    };
    let candidate = candidate.canonicalize().map_err(|error| {
        claw_api::ClawError::Config(format!("workspace root is not accessible: {error}"))
    })?;
    if !candidate.is_dir() {
        return Err(claw_api::ClawError::Config(format!(
            "workspace root is not a directory: {}",
            candidate.display()
        )));
    }
    Ok(candidate)
}

fn default_tui_theme() -> String {
    "catppuccin_mocha".to_string()
}

fn default_gui_font_size() -> u16 {
    14
}

fn default_gui_sidebar_width() -> u16 {
    256
}

fn default_gui_locale() -> String {
    "en".to_string()
}

fn default_gui_theme() -> String {
    "system".to_string()
}

fn default_log_retention_days() -> u32 {
    30
}

fn default_log_cleanup_interval_hours() -> u32 {
    24
}

fn default_log_queue_capacity() -> usize {
    512
}

fn default_split_mode() -> String {
    "single".to_string()
}

fn default_active_panel() -> String {
    "chat".to_string()
}

/// Memory configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    pub backend: String,
    pub path: PathBuf,
    /// Maximum stored entries; zero rejects new entries. Changes require a restart.
    pub max_entries: usize,
    pub embedding_model: Option<String>,
}

/// Security configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityConfig {
    pub allowed_commands: Vec<String>,
    pub blocked_commands: Vec<String>,
    pub allowed_paths: Vec<PathBuf>,
    pub blocked_paths: Vec<PathBuf>,
    pub sandbox_enabled: bool,
    #[serde(default = "default_policy_mode")]
    pub policy_mode: String,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default = "default_allowed_methods")]
    pub allowed_methods: Vec<String>,
}

/// Default limits for tool execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsConfig {
    pub default_timeout_ms: u64,
    pub max_output_bytes: usize,
    pub max_concurrency: usize,
}

/// Sources for data-only extensions. An empty default keeps existing TOML
/// configurations compatible and avoids implicit workspace scanning.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ExtensionsConfig {
    #[serde(default)]
    pub skills: Vec<SkillSourceConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSourceConfig {
    pub path: PathBuf,
    #[serde(default)]
    pub required: bool,
    /// Optional per-model-call deadline in milliseconds for runs that execute
    /// this skill source's skills. `None` keeps today's behaviour: the skill
    /// model call is bounded only by the task budget's own deadline.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Existing device transports supported by the robot runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RobotTransportConfig {
    Tcp { addr: SocketAddr },
}

/// Configuration for the optional robot control runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RobotConfig {
    pub transport: RobotTransportConfig,
    #[serde(default = "default_robot_owner")]
    pub owner: String,
    /// Stable identity registered by the host; changes require a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub robot_id: Option<String>,
    #[serde(default = "default_max_linear_mm_s")]
    pub max_linear_mm_s: i32,
    #[serde(default = "default_max_angular_mdeg_s")]
    pub max_angular_mdeg_s: i32,
    #[serde(default = "default_max_motion_duration_ms")]
    pub max_motion_duration_ms: u64,
    #[serde(default = "default_lease_duration_ms")]
    pub lease_duration_ms: u64,
    #[serde(default = "default_telemetry_timeout_ms")]
    pub telemetry_timeout_ms: u64,
    #[serde(default = "default_command_timeout_ms")]
    pub command_timeout_ms: u64,
    /// Host assurance mode.  Only `Guarded` is accepted; an explicit legacy
    /// selection is rejected at deserialization (fail-closed) and is not a
    /// claim of hardware safety certification.
    #[serde(default, skip_serializing_if = "is_default_assurance_mode")]
    pub assurance_mode: RobotAssuranceMode,
    /// Requested device protocol.  Auto preserves the existing V1 transport
    /// unless a future capability handshake proves V2 support.
    #[serde(default, skip_serializing_if = "is_auto_protocol_mode")]
    pub protocol_mode: RobotProtocolMode,
    /// Explicit acceleration bound for Guarded motion.  It is intentionally
    /// optional so legacy configurations do not acquire an unverified limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_acceleration_mm_s2: Option<u32>,
    /// Explicit braking/deceleration bound for Guarded motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_deceleration_mm_s2: Option<u32>,
    /// Explicit jerk bound for Guarded motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_jerk_mm_s3: Option<u32>,
    /// Minimum person/obstacle clearance for Guarded motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_clearance_mm: Option<u32>,
    /// Additional conservative clearance margin added to `min_clearance_mm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_margin_mm: Option<u32>,
    /// Maximum host-observed age of enriched telemetry for Guarded motion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_telemetry_age_ms: Option<u32>,
    /// Maximum configured age for the device timestamp proof.  Without a
    /// trusted clock-synchronization contract this is enforced against host
    /// receive age; the device timestamp itself is checked for integrity and
    /// monotonicity only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_device_timestamp_age_ms: Option<u32>,
}

/// Workspace configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub root: PathBuf,
    /// Explicitly approved local roots shown in the workspace switcher.
    /// Keeping this list in the durable config prevents a presentation layer
    /// from becoming the source of truth for workspace access.
    #[serde(default)]
    pub managed_roots: Vec<PathBuf>,
    pub memory_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub temp_dir: PathBuf,
    /// Number of days to retain generated diagnostic logs. Audit and recovery
    /// files are never removed by this policy.
    #[serde(default = "default_log_retention_days")]
    pub log_retention_days: u32,
    /// How often the bounded diagnostic-log worker rechecks retention.
    #[serde(default = "default_log_cleanup_interval_hours")]
    pub log_cleanup_interval_hours: u32,
    /// Maximum number of diagnostic records waiting for the writer thread.
    #[serde(default = "default_log_queue_capacity")]
    pub log_queue_capacity: usize,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            default_timeout_ms: 30_000,
            max_output_bytes: 1024 * 1024,
            max_concurrency: 4,
        }
    }
}

fn default_policy_mode() -> String {
    "whitelist_auto".to_string()
}

fn default_robot_owner() -> String {
    "claw".to_string()
}

fn default_max_linear_mm_s() -> i32 {
    1_000
}

fn default_max_angular_mdeg_s() -> i32 {
    180_000
}

fn default_max_motion_duration_ms() -> u64 {
    10_000
}

fn default_lease_duration_ms() -> u64 {
    5_000
}

fn default_telemetry_timeout_ms() -> u64 {
    1_000
}

fn default_command_timeout_ms() -> u64 {
    1_000
}

fn is_default_assurance_mode(mode: &RobotAssuranceMode) -> bool {
    *mode == RobotAssuranceMode::Guarded
}

fn is_auto_protocol_mode(mode: &RobotProtocolMode) -> bool {
    *mode == RobotProtocolMode::Auto
}

fn default_allowed_methods() -> Vec<String> {
    vec!["GET".to_string()]
}

fn default_api_format() -> String {
    "openai".to_string()
}

fn default_true() -> bool {
    true
}

fn default_top_p() -> f32 {
    1.0
}

fn default_request_timeout() -> u64 {
    120
}

fn default_max_retries() -> u32 {
    3
}

fn default_max_concurrent_runs() -> usize {
    4
}

fn default_max_outstanding_runs() -> usize {
    256
}

fn default_terminal_retention_days() -> u32 {
    30
}

fn default_max_terminal_requests() -> usize {
    10_000
}

fn default_ollama_api_format() -> String {
    "ollama".to_string()
}

fn validate_agent_config(config: &AgentConfig) -> claw_api::Result<()> {
    if !config.top_p.is_finite() || !(0.0..=1.0).contains(&config.top_p) {
        return Err(claw_api::ClawError::Config(
            "agent.top_p must be between 0 and 1".to_string(),
        ));
    }
    for (name, value) in [
        ("frequency_penalty", config.frequency_penalty),
        ("presence_penalty", config.presence_penalty),
    ] {
        if !value.is_finite() || !(-2.0..=2.0).contains(&value) {
            return Err(claw_api::ClawError::Config(format!(
                "agent.{name} must be between -2 and 2"
            )));
        }
    }
    if config.stop_sequences.len() > 4
        || config
            .stop_sequences
            .iter()
            .any(|stop| stop.is_empty() || stop.len() > 256)
    {
        return Err(claw_api::ClawError::Config(
            "agent.stop_sequences must contain at most 4 entries of 1-256 bytes".to_string(),
        ));
    }
    if config.max_retries > 10 {
        return Err(claw_api::ClawError::Config(
            "agent.max_retries must not exceed 10".to_string(),
        ));
    }
    if config.max_concurrent_runs == 0 {
        return Err(claw_api::ClawError::Config(
            "agent.max_concurrent_runs must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

fn validate_runtime_config(config: &RuntimeConfig) -> claw_api::Result<()> {
    config
        .resources
        .validate()
        .map_err(claw_api::ClawError::Config)?;
    if config.max_outstanding_runs == 0 || config.max_terminal_requests == 0 {
        return Err(claw_api::ClawError::Config(
            "runtime capacity limits must be greater than zero".to_string(),
        ));
    }
    Ok(())
}

fn default_sidebar_width() -> u16 {
    20
}

fn default_header_height() -> u16 {
    3
}

fn default_tick_rate_ms() -> u64 {
    50
}

impl Config {
    /// Load configuration from file
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or the TOML content is invalid.
    pub fn load(path: &Path) -> claw_api::Result<Self> {
        let config: Self = load_primary_or_backup(path, |content| {
            let config: Self = toml::from_str(content).map_err(|error| error.to_string())?;
            validate_agent_config(&config.agent).map_err(|error| error.to_string())?;
            validate_runtime_config(&config.runtime).map_err(|error| error.to_string())?;
            Ok(config)
        })?;
        validate_agent_config(&config.agent)?;
        validate_runtime_config(&config.runtime)?;
        Ok(config)
    }

    /// Return a display-only copy with every provider credential replaced.
    /// Persisting this copy is intentionally unsupported; it exists for status
    /// and diagnostic output that may be captured in terminals or CI logs.
    #[must_use]
    pub fn redacted_for_display(&self) -> Self {
        let mut redacted = self.clone();
        for provider in [
            &mut redacted.providers.anthropic,
            &mut redacted.providers.openai,
            &mut redacted.providers.google,
            &mut redacted.providers.azure,
            &mut redacted.providers.groq,
            &mut redacted.providers.deepseek,
            &mut redacted.providers.together,
            &mut redacted.providers.fireworks,
        ] {
            if let Some(provider) = provider.as_mut()
                && provider.api_key.is_some()
            {
                provider.api_key = Some("[REDACTED]".to_string());
            }
        }
        if let Some(provider) = redacted.providers.ollama.as_mut()
            && provider.api_key.is_some()
        {
            provider.api_key = Some("[REDACTED]".to_string());
        }
        for provider in &mut redacted.providers.custom {
            if provider.api_key.is_some() {
                provider.api_key = Some("[REDACTED]".to_string());
            }
        }
        redacted
    }

    /// Save configuration to file
    /// # Errors
    ///
    /// Returns an error if serialization fails or the file cannot be written.
    pub fn save(&self, path: &Path) -> claw_api::Result<()> {
        validate_agent_config(&self.agent)?;
        validate_runtime_config(&self.runtime)?;
        let content = toml::to_string_pretty(self)
            .map_err(|e| claw_api::ClawError::Config(format!("序列化配置失败: {e}")))?;
        atomic_save_with_backup(path, content.as_bytes())
    }

    /// Return a validated merged copy with a sparse patch applied.
    ///
    /// # Errors
    ///
    /// Returns an error when the patch contains an invalid value.
    pub fn patched(&self, patch: &ConfigPatch) -> claw_api::Result<Self> {
        let mut candidate = self.clone();
        patch.apply_to(&mut candidate)?;
        validate_agent_config(&candidate.agent)?;
        validate_runtime_config(&candidate.runtime)?;
        Ok(candidate)
    }

    /// Atomically merge a sparse patch into one configuration layer.
    ///
    /// Only fields present in `patch` are serialized, so merged defaults and
    /// transient keyring credentials can never be flattened into this layer.
    ///
    /// # Errors
    ///
    /// Returns an error when the layer is invalid or the atomic save fails.
    pub fn save_patch(path: &Path, patch: &ConfigPatch) -> claw_api::Result<()> {
        let mut patch = patch.clone();
        if let Some(model) = patch.agent.as_mut().and_then(|agent| agent.model.as_mut()) {
            *model = model.trim().to_string();
        }
        if let Some(theme) = patch.tui.as_mut().and_then(|tui| tui.theme.as_mut()) {
            *theme = theme.trim().to_string();
        }
        if let Some(locale) = patch.gui.as_mut().and_then(|gui| gui.locale.as_mut()) {
            *locale = locale.trim().to_string();
        }
        let default_config = profile_default_config();
        let mut validation = default_config.clone();
        patch.apply_to(&mut validation)?;
        let base = toml::Value::try_from(default_config)
            .map_err(|error| claw_api::ClawError::Config(format!("序列化默认配置失败: {error}")))?;
        let mut overlay = if config_layer_exists(path) {
            load_primary_or_backup(path, |content| parse_config_overlay(content, &base))?
        } else {
            toml::Value::Table(toml::map::Map::new())
        };
        let encoded_patch = toml::to_string(&patch)
            .map_err(|error| claw_api::ClawError::Config(format!("序列化配置补丁失败: {error}")))?;
        let patch_value = toml::from_str::<toml::Value>(&encoded_patch)
            .map_err(|error| claw_api::ClawError::Config(format!("解析配置补丁失败: {error}")))?;
        merge_toml_values(&mut overlay, patch_value);
        let content = toml::to_string_pretty(&overlay)
            .map_err(|error| claw_api::ClawError::Config(format!("序列化配置层失败: {error}")))?;
        atomic_save_with_backup(path, content.as_bytes())
    }

    /// Get default configuration path
    #[must_use]
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("claw")
            .join("config.toml")
    }

    /// Resolve the standard global/project layers for a working directory.
    #[must_use]
    pub fn standard_paths(current_dir: &Path) -> ConfigLayerPaths {
        let direct_local = current_dir.join("config.toml");
        let local = if config_layer_exists(&direct_local) {
            direct_local
        } else {
            current_dir.join(".claw").join("config.toml")
        };
        ConfigLayerPaths {
            global: Self::default_path(),
            local,
        }
    }

    /// Merge global and local configuration while surfacing any existing-file error.
    ///
    /// # Errors
    ///
    /// Returns an error when an existing configuration cannot be read, parsed, or merged.
    pub fn try_load_with_fallback(local_path: &Path, global_path: &Path) -> claw_api::Result<Self> {
        let default_config = profile_default_config();

        let serialized = toml::to_string(&default_config)
            .map_err(|error| claw_api::ClawError::Config(format!("序列化默认配置失败: {error}")))?;
        let mut base_toml = toml::from_str::<toml::Value>(&serialized)
            .map_err(|error| claw_api::ClawError::Config(format!("解析默认配置失败: {error}")))?;

        for path in [global_path, local_path] {
            if !config_layer_exists(path) {
                continue;
            }
            let overlay =
                load_primary_or_backup(path, |content| parse_config_overlay(content, &base_toml))?;
            merge_toml_values(&mut base_toml, overlay);
        }

        let config = base_toml
            .try_into::<Config>()
            .map_err(|error| claw_api::ClawError::Config(format!("合并后的配置无效: {error}")))?;
        validate_agent_config(&config.agent)?;
        validate_runtime_config(&config.runtime)?;
        Ok(config)
    }
}

fn profile_default_config() -> Config {
    #[cfg(feature = "embedded")]
    {
        Config::embedded_default()
    }
    #[cfg(not(feature = "embedded"))]
    {
        Config::default()
    }
}

fn parse_config_overlay(content: &str, base: &toml::Value) -> Result<toml::Value, String> {
    let overlay = toml::from_str::<toml::Value>(content).map_err(|error| error.to_string())?;
    let mut candidate = base.clone();
    merge_toml_values(&mut candidate, overlay.clone());
    let candidate: Config = candidate
        .try_into::<Config>()
        .map_err(|error| format!("merged configuration is invalid: {error}"))?;
    validate_agent_config(&candidate.agent).map_err(|error| error.to_string())?;
    validate_runtime_config(&candidate.runtime).map_err(|error| error.to_string())?;
    Ok(overlay)
}

/// Read and parse a configuration, falling back only to a previously committed
/// preimage that independently passes the same parser. The damaged primary is
/// left untouched for diagnosis; a warning names the recovery source.
fn load_primary_or_backup<T, F>(path: &Path, parse: F) -> claw_api::Result<T>
where
    F: Fn(&str) -> Result<T, String>,
{
    let primary = std::fs::read_to_string(path);
    if let Ok(content) = &primary
        && let Ok(parsed) = parse(content)
    {
        return Ok(parsed);
    }

    for backup in config_backup_candidates(path) {
        let Ok(content) = std::fs::read_to_string(&backup) else {
            continue;
        };
        if let Ok(parsed) = parse(&content) {
            tracing::warn!(
                primary = %path.display(),
                backup = %backup.display(),
                "configuration primary is unreadable or invalid; using verified preimage"
            );
            return Ok(parsed);
        }
    }

    match primary {
        Err(error) => Err(claw_api::ClawError::Io(format!(
            "读取配置文件 {} 失败且无有效备份: {error}",
            path.display()
        ))),
        Ok(content) => Err(claw_api::ClawError::Config(format!(
            "解析配置文件 {} 失败且无有效备份: {}",
            path.display(),
            parse(&content)
                .err()
                .unwrap_or_else(|| "unknown parse error".to_string())
        ))),
    }
}

fn config_backup_candidates(path: &Path) -> Vec<PathBuf> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let Some(label) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let prefix = format!(".{label}.claw-backup-");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut backups = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect::<Vec<_>>();
    backups.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    backups
}

fn config_layer_exists(path: &Path) -> bool {
    path.exists() || !config_backup_candidates(path).is_empty()
}

/// 原子保存配置：临时文件 + 预映像备份 + 重命名切换。
///
/// 激活重命名（临时 → 主路径）失败时尽力把预映像备份恢复回主路径；恢复失败会
/// 显式返回合并错误，不静默丢弃。重命名成功后的父目录 fsync 若失败，操作返回
/// `Err`；本函数不回滚已激活的重命名，残留的可见性/持久性恢复归上层恢复路径
/// （与 runtime `publish_file` 语义一致），不在 config 内保留常驻不确定状态机。
fn atomic_save_with_backup(path: &Path, content: &[u8]) -> claw_api::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| claw_api::ClawError::Io(format!("创建配置目录失败: {error}")))?;
    let label = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            claw_api::ClawError::Config("配置路径必须包含有效 UTF-8 文件名".to_string())
        })?;
    let id = format!(
        "{}-{}",
        chrono_like_timestamp(),
        NEXT_CONFIG_TRANSACTION.fetch_add(1, Ordering::Relaxed)
    );
    let temporary = parent.join(format!(".{label}.claw-tmp-{id}"));
    let backup = parent.join(format!(".{label}.claw-backup-{id}"));

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|error| claw_api::ClawError::Io(format!("创建配置事务文件失败: {error}")))?;
    if let Err(error) = file.write_all(content).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&temporary);
        return Err(claw_api::ClawError::Io(format!(
            "同步配置事务文件失败: {error}"
        )));
    }
    drop(file);

    let had_previous = path.exists();
    if had_previous && let Err(error) = std::fs::rename(path, &backup) {
        let _ = std::fs::remove_file(&temporary);
        return Err(claw_api::ClawError::Io(format!(
            "创建配置预映像备份失败: {error}"
        )));
    }
    if let Err(activation) = std::fs::rename(&temporary, path) {
        if had_previous {
            match std::fs::rename(&backup, path) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&temporary);
                    return Err(claw_api::ClawError::Io(format!(
                        "激活新配置失败: {activation}"
                    )));
                }
                Err(restore) => {
                    let _ = std::fs::remove_file(&temporary);
                    return Err(claw_api::ClawError::Io(format!(
                        "激活新配置失败: {activation}; 回滚预映像也失败: {restore}"
                    )));
                }
            }
        }
        let _ = std::fs::remove_file(&temporary);
        return Err(claw_api::ClawError::Io(format!(
            "激活新配置失败: {activation}"
        )));
    }
    sync_parent_directory(parent)?;
    prune_config_backups(parent, label, 5);
    Ok(())
}

fn chrono_like_timestamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

#[cfg(test)]
std::thread_local! {
    static CONFIG_IO_FAIL_ONCE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn fail_config_io_once(stage: &str) -> std::io::Result<()> {
    CONFIG_IO_FAIL_ONCE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if *guard == Some(stage) {
            *guard = None;
            return Err(std::io::Error::other(format!(
                "injected config IO fault: {stage}"
            )));
        }
        Ok(())
    })
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> claw_api::Result<()> {
    std::fs::File::open(parent)
        .and_then(|directory| {
            #[cfg(test)]
            fail_config_io_once("directory-sync")?;
            directory.sync_all()
        })
        .map_err(|error| claw_api::ClawError::Io(format!("同步配置目录失败: {error}")))
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> claw_api::Result<()> {
    #[cfg(test)]
    fail_config_io_once("directory-sync")
        .map_err(|error| claw_api::ClawError::Io(format!("同步配置目录失败: {error}")))?;
    Ok(())
}

fn prune_config_backups(parent: &Path, label: &str, keep: usize) {
    let prefix = format!(".{label}.claw-backup-");
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let mut backups = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect::<Vec<_>>();
    backups.sort_by(|left, right| right.file_name().cmp(&left.file_name()));
    for stale in backups.into_iter().skip(keep) {
        let _ = std::fs::remove_file(stale);
    }
}

fn merge_toml_values(base: &mut toml::Value, over: toml::Value) {
    match (base, over) {
        (toml::Value::Table(base_table), toml::Value::Table(over_table)) => {
            for (k, v) in over_table {
                if let Some(base_val) = base_table.get_mut(&k) {
                    merge_toml_values(base_val, v);
                } else {
                    base_table.insert(k, v);
                }
            }
        }
        (base_val, over_val) => {
            *base_val = over_val;
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            runtime: RuntimeConfig::default(),
            agent: AgentConfig {
                name: DEFAULT_AGENT_NAME.to_string(),
                model: DEFAULT_MODEL.to_string(),
                temperature: DEFAULT_TEMPERATURE,
                max_tokens: DEFAULT_MAX_TOKENS,
                system_prompt: None,
                top_p: 1.0,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
                context_window: 0,
                stop_sequences: Vec::new(),
                request_timeout_secs: 120,
                max_retries: 3,
                max_concurrent_runs: 4,
                stream: true,
                skill_guidance: claw_api::skill::SkillGuidance::Structured,
            },
            providers: ProvidersConfig {
                anthropic: Some(ProviderConfig {
                    api_key: None,
                    base_url: None,
                    model: DEFAULT_MODEL.to_string(),
                    enabled: true,
                    api_format: "anthropic".to_string(),
                    display_name: None,
                }),
                ..Default::default()
            },
            memory: MemoryConfig {
                backend: DEFAULT_MEMORY_BACKEND.to_string(),
                path: PathBuf::from(DEFAULT_MEMORY_PATH),
                max_entries: DEFAULT_MAX_ENTRIES,
                embedding_model: None,
            },
            security: SecurityConfig {
                allowed_commands: DEFAULT_ALLOWED_COMMANDS
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                blocked_commands: DEFAULT_BLOCKED_COMMANDS
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                allowed_paths: vec![],
                blocked_paths: DEFAULT_BLOCKED_PATHS.iter().map(PathBuf::from).collect(),
                sandbox_enabled: true,
                policy_mode: default_policy_mode(),
                allowed_domains: vec![],
                allowed_methods: default_allowed_methods(),
            },
            tools: ToolsConfig::default(),
            extensions: ExtensionsConfig::default(),
            robot: None,
            workspace: WorkspaceConfig {
                root: PathBuf::from(DEFAULT_WORKSPACE_ROOT),
                managed_roots: vec![PathBuf::from(DEFAULT_WORKSPACE_ROOT)],
                memory_dir: PathBuf::from(DEFAULT_MEMORY_DIR),
                logs_dir: PathBuf::from(DEFAULT_LOGS_DIR),
                temp_dir: PathBuf::from(DEFAULT_TEMP_DIR),
                log_retention_days: default_log_retention_days(),
                log_cleanup_interval_hours: default_log_cleanup_interval_hours(),
                log_queue_capacity: default_log_queue_capacity(),
            },
            tui: TuiConfig::default(),
            gui: GuiConfig::default(),
        }
    }
}

impl Config {
    /// Create an embedded-optimized default configuration for resource-constrained devices.
    /// Uses smaller memory limits, lower token counts, and stricter timeouts.
    #[must_use]
    pub fn embedded_default() -> Self {
        Self {
            runtime: RuntimeConfig::default(),
            agent: AgentConfig {
                name: DEFAULT_AGENT_NAME.to_string(),
                model: "llama3.2:latest".to_string(),
                temperature: EMBEDDED_DEFAULT_TEMPERATURE,
                max_tokens: EMBEDDED_MAX_TOKENS,
                system_prompt: None,
                top_p: 1.0,
                frequency_penalty: 0.0,
                presence_penalty: 0.0,
                context_window: 0,
                stop_sequences: Vec::new(),
                request_timeout_secs: 30,
                max_retries: 1,
                max_concurrent_runs: 1,
                stream: true,
                skill_guidance: claw_api::skill::SkillGuidance::Structured,
            },
            providers: ProvidersConfig {
                anthropic: None,
                openai: None,
                ollama: Some(OllamaProviderConfig {
                    api_key: None,
                    base_url: Some(OLLAMA_DEFAULT_URL.to_string()),
                    model: "llama3.2:latest".to_string(),
                    enabled: true,
                    api_format: "ollama".to_string(),
                    display_name: None,
                }),
                ..Default::default()
            },
            memory: MemoryConfig {
                backend: DEFAULT_MEMORY_BACKEND.to_string(),
                path: PathBuf::from(DEFAULT_MEMORY_PATH),
                max_entries: EMBEDDED_MAX_MEMORY_ENTRIES,
                embedding_model: None,
            },
            security: SecurityConfig {
                allowed_commands: DEFAULT_ALLOWED_COMMANDS
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                blocked_commands: DEFAULT_BLOCKED_COMMANDS
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                allowed_paths: vec![],
                blocked_paths: DEFAULT_BLOCKED_PATHS.iter().map(PathBuf::from).collect(),
                sandbox_enabled: true,
                policy_mode: default_policy_mode(),
                allowed_domains: vec![],
                allowed_methods: default_allowed_methods(),
            },
            tools: ToolsConfig {
                default_timeout_ms: EMBEDDED_HTTP_TIMEOUT_SECS * 1000,
                max_output_bytes: EMBEDDED_MAX_RESPONSE_SIZE_BYTES,
                max_concurrency: 2,
            },
            extensions: ExtensionsConfig::default(),
            robot: None,
            workspace: WorkspaceConfig {
                root: PathBuf::from(DEFAULT_WORKSPACE_ROOT),
                managed_roots: vec![PathBuf::from(DEFAULT_WORKSPACE_ROOT)],
                memory_dir: PathBuf::from(DEFAULT_MEMORY_DIR),
                logs_dir: PathBuf::from(DEFAULT_LOGS_DIR),
                temp_dir: PathBuf::from(DEFAULT_TEMP_DIR),
                log_retention_days: default_log_retention_days(),
                log_cleanup_interval_hours: default_log_cleanup_interval_hours(),
                log_queue_capacity: default_log_queue_capacity(),
            },
            tui: TuiConfig {
                compact_mode: true,
                smooth_scroll: false,
                sidebar_visible: false,
                ..Default::default()
            },
            gui: GuiConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn skill_guidance_defaults_roundtrips_and_sparse_patch_preserves_other_settings() {
        use claw_api::skill::SkillGuidance;
        let mut config = Config::default();
        assert_eq!(config.agent.skill_guidance, SkillGuidance::Structured);
        assert_eq!(
            Config::embedded_default().agent.skill_guidance,
            SkillGuidance::Structured
        );
        let original_model = config.agent.model.clone();
        let patch: super::ConfigPatch =
            toml::from_str("[agent]\nskill_guidance = 'concise'").unwrap();
        patch.apply_to(&mut config).unwrap();
        assert_eq!(config.agent.model, original_model);
        assert_eq!(config.agent.skill_guidance, SkillGuidance::Concise);
        let encoded = toml::to_string(&config).unwrap();
        assert_eq!(
            toml::from_str::<Config>(&encoded)
                .unwrap()
                .agent
                .skill_guidance,
            SkillGuidance::Concise
        );
        assert!(
            toml::from_str::<super::ConfigPatch>("[agent]\nskill_guidance = 'unknown'").is_err()
        );
    }

    #[test]
    fn gui_locale_defaults_to_en_and_roundtrips_allowed_locales() {
        let config = Config::default();
        assert_eq!(config.gui.locale, "en");

        // 缺失 locale 时 GuiConfig 反序列化默认回退 en。
        let loaded: GuiConfig = toml::from_str("font_size = 13").unwrap();
        assert_eq!(loaded.locale, "en");

        // 允许集合内往返。
        for locale in ["en", "zh-CN"] {
            let patch: super::ConfigPatch =
                toml::from_str(&format!("[gui]\nlocale = '{locale}'")).unwrap();
            let mut candidate = Config::default();
            patch.apply_to(&mut candidate).unwrap();
            assert_eq!(candidate.gui.locale, locale);
            let encoded = toml::to_string(&candidate).unwrap();
            let back: Config = toml::from_str(&encoded).unwrap();
            assert_eq!(back.gui.locale, locale);
        }
    }

    #[test]
    fn gui_locale_rejects_unknown_value() {
        let patch: super::ConfigPatch = toml::from_str("[gui]\nlocale = 'fr'").unwrap();
        let mut candidate = Config::default();
        assert!(patch.apply_to(&mut candidate).is_err());
        assert_eq!(candidate.gui.locale, "en");
    }
    use super::*;
    use std::path::PathBuf;

    /// 辅助函数：创建临时测试文件路径
    fn temp_config_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("claw_config_test_{}", name));
        path.set_extension("toml");
        path
    }

    /// 辅助函数：清理临时文件
    fn cleanup(path: &PathBuf) {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::debug!("Temp file cleanup failed ({}): {}", path.display(), e);
        }
        let Some(parent) = path.parent() else {
            return;
        };
        let Some(label) = path.file_name().and_then(|name| name.to_str()) else {
            return;
        };
        let prefix = format!(".{label}.claw-");
        if let Ok(entries) = std::fs::read_dir(parent) {
            for candidate in entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
            {
                if candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
                {
                    let _ = std::fs::remove_file(candidate);
                }
            }
        }
    }

    #[test]
    fn test_default_config_has_all_fields_populated() {
        let config = Config::default();

        // 验证 agent 配置存在且字段非空
        assert!(!config.agent.name.is_empty());
        assert!(!config.agent.model.is_empty());

        // 验证 providers 配置存在
        assert!(config.providers.anthropic.is_some());

        // 验证 memory 配置存在且字段非空
        assert!(!config.memory.backend.is_empty());
        assert!(!config.memory.path.as_os_str().is_empty());
        assert!(config.memory.max_entries > 0);

        // 验证 security 配置存在
        assert!(!config.security.allowed_commands.is_empty());
        assert!(!config.security.blocked_commands.is_empty());

        // 验证 workspace 配置存在且字段非空
        assert!(!config.workspace.root.as_os_str().is_empty());
        assert!(!config.workspace.memory_dir.as_os_str().is_empty());
        assert!(!config.workspace.logs_dir.as_os_str().is_empty());
        assert!(!config.workspace.temp_dir.as_os_str().is_empty());
        assert_eq!(config.workspace.log_retention_days, 30);
        assert_eq!(config.workspace.log_cleanup_interval_hours, 24);
        assert!(config.workspace.log_queue_capacity >= 64);
    }

    #[test]
    fn test_default_agent_config_values() {
        let config = Config::default();

        assert_eq!(config.agent.name, DEFAULT_AGENT_NAME);
        assert_eq!(config.agent.model, DEFAULT_MODEL);
        assert_eq!(config.agent.temperature, DEFAULT_TEMPERATURE);
        assert_eq!(config.agent.max_tokens, DEFAULT_MAX_TOKENS);
        assert!(config.agent.system_prompt.is_none());
        assert_eq!(config.agent.top_p, 1.0);
        assert_eq!(config.agent.frequency_penalty, 0.0);
        assert_eq!(config.agent.presence_penalty, 0.0);
        assert!(config.agent.stop_sequences.is_empty());
        assert_eq!(config.agent.request_timeout_secs, 120);
        assert_eq!(config.agent.max_retries, 3);
        assert_eq!(config.agent.max_concurrent_runs, 4);
    }

    #[test]
    fn runtime_defaults_and_legacy_ollama_config_are_bounded() {
        let config = Config::default();
        assert_eq!(config.runtime.max_outstanding_runs, 256);
        assert_eq!(config.runtime.terminal_retention_days, 30);
        assert_eq!(config.runtime.max_terminal_requests, 10_000);

        let legacy: OllamaProviderConfig = toml::from_str(
            r#"
api_key = "local"
base_url = "http://localhost:11434"
model = "llama3"
enabled = true
"#,
        )
        .expect("legacy Ollama config should remain readable");
        assert_eq!(legacy.api_format, "ollama");
    }

    #[test]
    fn test_default_providers_config_values() {
        let config = Config::default();

        let anthropic = config.providers.anthropic.as_ref().unwrap();
        assert!(anthropic.enabled);
        assert_eq!(anthropic.model, DEFAULT_MODEL);
        assert!(anthropic.api_key.is_none());
        assert!(anthropic.base_url.is_none());

        assert!(config.providers.openai.is_none());
        assert!(config.providers.ollama.is_none());
    }

    #[test]
    fn test_default_memory_config_values() {
        let config = Config::default();

        assert_eq!(config.memory.backend, DEFAULT_MEMORY_BACKEND);
        assert_eq!(config.memory.path, PathBuf::from(DEFAULT_MEMORY_PATH));
        assert_eq!(config.memory.max_entries, DEFAULT_MAX_ENTRIES);
        assert!(config.memory.embedding_model.is_none());
    }

    #[test]
    fn test_default_security_config_values() {
        let config = Config::default();

        assert!(config.security.sandbox_enabled);
        for cmd in DEFAULT_ALLOWED_COMMANDS {
            assert!(config.security.allowed_commands.contains(&cmd.to_string()));
        }
        for cmd in DEFAULT_BLOCKED_COMMANDS {
            assert!(config.security.blocked_commands.contains(&cmd.to_string()));
        }
        for path in DEFAULT_BLOCKED_PATHS {
            assert!(config.security.blocked_paths.contains(&PathBuf::from(path)));
        }
    }

    #[test]
    fn test_default_workspace_config_values() {
        let config = Config::default();

        assert_eq!(config.workspace.root, PathBuf::from(DEFAULT_WORKSPACE_ROOT));
        assert_eq!(
            config.workspace.memory_dir,
            PathBuf::from(DEFAULT_MEMORY_DIR)
        );
        assert_eq!(config.workspace.logs_dir, PathBuf::from(DEFAULT_LOGS_DIR));
        assert_eq!(config.workspace.temp_dir, PathBuf::from(DEFAULT_TEMP_DIR));
        assert_eq!(config.workspace.log_retention_days, 30);
        assert_eq!(config.workspace.log_cleanup_interval_hours, 24);
        assert_eq!(config.workspace.log_queue_capacity, 512);
    }

    #[test]
    fn test_serialization_round_trip() {
        let config = Config::default();

        // 序列化为 TOML
        let toml_str = toml::to_string_pretty(&config).expect("序列化失败");
        assert!(!toml_str.is_empty());

        // 从 TOML 反序列化
        let parsed: Config = toml::from_str(&toml_str).expect("反序列化失败");

        // 验证 round-trip 后数据一致
        assert_eq!(config.agent.name, parsed.agent.name);
        assert_eq!(config.agent.model, parsed.agent.model);
        assert_eq!(config.agent.temperature, parsed.agent.temperature);
        assert_eq!(config.agent.max_tokens, parsed.agent.max_tokens);
        assert_eq!(config.agent.system_prompt, parsed.agent.system_prompt);
        assert_eq!(config.memory.backend, parsed.memory.backend);
        assert_eq!(config.memory.path, parsed.memory.path);
        assert_eq!(config.memory.max_entries, parsed.memory.max_entries);
        assert_eq!(
            config.security.sandbox_enabled,
            parsed.security.sandbox_enabled
        );
        assert_eq!(
            config.security.allowed_commands,
            parsed.security.allowed_commands
        );
        assert_eq!(
            config.security.blocked_commands,
            parsed.security.blocked_commands
        );
        assert_eq!(config.workspace.root, parsed.workspace.root);
    }

    #[test]
    fn test_save_and_load_config() {
        let path = temp_config_path("save_load");
        cleanup(&path);

        let config = Config::default();

        // 保存配置
        config.save(&path).expect("保存配置失败");
        assert!(path.exists());

        // 加载配置
        let loaded = Config::load(&path).expect("加载配置失败");

        // 验证加载的配置与原始配置一致
        assert_eq!(config.agent.name, loaded.agent.name);
        assert_eq!(config.agent.model, loaded.agent.model);
        assert_eq!(config.memory.backend, loaded.memory.backend);
        assert_eq!(config.memory.max_entries, loaded.memory.max_entries);
        assert_eq!(
            config.security.sandbox_enabled,
            loaded.security.sandbox_enabled
        );
        assert_eq!(config.workspace.root, loaded.workspace.root);

        cleanup(&path);
    }

    #[test]
    fn test_load_nonexistent_file_returns_error() {
        let path = PathBuf::from("/tmp/nonexistent_claw_config_12345.toml");
        let result = Config::load(&path);
        assert!(result.is_err());
    }

    #[test]
    fn test_load_invalid_toml_returns_error() {
        let path = temp_config_path("invalid_toml");
        cleanup(&path);

        // 写入无效的 TOML 内容
        std::fs::write(&path, "this is not valid toml [[[[]]]]").expect("写入测试文件失败");
        assert!(path.exists());

        let result = Config::load(&path);
        assert!(result.is_err());

        cleanup(&path);
    }

    #[test]
    fn test_load_empty_file_returns_error() {
        let path = temp_config_path("empty");
        cleanup(&path);

        // 创建空文件
        std::fs::write(&path, "").expect("写入空文件失败");
        assert!(path.exists());

        let result = Config::load(&path);
        assert!(result.is_err());

        cleanup(&path);
    }

    #[test]
    fn test_load_missing_required_fields_returns_error() {
        let path = temp_config_path("missing_fields");
        cleanup(&path);

        // 写入缺少必要字段的 TOML
        let partial_toml = r#"
[agent]
name = "Test"
        "#;
        std::fs::write(&path, partial_toml).expect("写入测试文件失败");
        assert!(path.exists());

        let result = Config::load(&path);
        assert!(result.is_err());

        cleanup(&path);
    }

    #[test]
    fn test_save_creates_file() {
        let path = temp_config_path("save_creates");
        cleanup(&path);

        // 确保文件不存在
        assert!(!path.exists());

        let config = Config::default();
        config.save(&path).expect("保存配置失败");

        // 验证文件已创建
        assert!(path.exists());

        cleanup(&path);
    }

    #[test]
    fn test_saved_file_is_valid_toml() {
        let path = temp_config_path("valid_toml");
        cleanup(&path);

        let config = Config::default();
        config.save(&path).expect("保存配置失败");
        assert!(path.exists());

        // 读取文件内容并验证是有效的 TOML
        let content = std::fs::read_to_string(&path).expect("读取文件失败");
        let _: toml::Value = toml::from_str(&content).expect("不是有效的 TOML");

        cleanup(&path);
    }

    #[test]
    fn test_load_with_custom_config() {
        let path = temp_config_path("custom");
        cleanup(&path);

        // 创建自定义配置
        let custom_toml = r#"
[agent]
name = "CustomAgent"
model = "gpt-4"
temperature = 0.5
max_tokens = 2048

[providers]

[providers.openai]
api_key = "sk-test"
model = "gpt-4"
enabled = true

[memory]
backend = "sqlite"
path = "custom.db"
max_entries = 5000

[security]
sandbox_enabled = false
allowed_commands = ["ls"]
blocked_commands = []
allowed_paths = []
blocked_paths = []

[workspace]
root = "/workspace"
memory_dir = "/workspace/memory"
logs_dir = "/workspace/logs"
temp_dir = "/workspace/tmp"
        "#;
        std::fs::write(&path, custom_toml).expect("写入自定义配置失败");
        assert!(path.exists());

        let loaded = Config::load(&path).expect("加载自定义配置失败");

        assert_eq!(loaded.agent.name, "CustomAgent");
        assert_eq!(loaded.agent.model, "gpt-4");
        assert_eq!(loaded.agent.temperature, 0.5);
        assert_eq!(loaded.agent.max_tokens, 2048);
        assert!(loaded.providers.openai.is_some());
        assert!(loaded.providers.anthropic.is_none());
        assert_eq!(loaded.memory.backend, "sqlite");
        assert_eq!(loaded.memory.max_entries, 5000);
        assert!(!loaded.security.sandbox_enabled);
        assert_eq!(loaded.workspace.root, PathBuf::from("/workspace"));

        cleanup(&path);
    }

    #[test]
    fn test_config_clone() {
        let config = Config::default();
        let cloned = config.clone();

        assert_eq!(config.agent.name, cloned.agent.name);
        assert_eq!(config.agent.model, cloned.agent.model);
        assert_eq!(config.memory.max_entries, cloned.memory.max_entries);
    }

    #[test]
    fn robot_config_is_optional_and_round_trips() {
        let mut config = Config::default();
        assert!(config.robot.is_none());
        config.robot = Some(RobotConfig {
            transport: RobotTransportConfig::Tcp {
                addr: "127.0.0.1:9000".parse().unwrap(),
            },
            owner: "claw".to_string(),
            robot_id: None,
            max_linear_mm_s: 1_000,
            max_angular_mdeg_s: 180_000,
            max_motion_duration_ms: 10_000,
            lease_duration_ms: 5_000,
            telemetry_timeout_ms: 1_000,
            command_timeout_ms: 1_000,
            assurance_mode: RobotAssuranceMode::Guarded,
            protocol_mode: RobotProtocolMode::Auto,
            max_acceleration_mm_s2: None,
            max_deceleration_mm_s2: None,
            max_jerk_mm_s3: None,
            min_clearance_mm: None,
            safety_margin_mm: None,
            max_telemetry_age_ms: None,
            max_device_timestamp_age_ms: None,
        });

        let encoded = toml::to_string(&config).unwrap();
        let decoded: Config = toml::from_str(&encoded).unwrap();

        assert_eq!(decoded.robot, config.robot);
    }

    #[test]
    fn robot_config_defaults_to_guarded_and_omits_default_wire_fields() {
        let config: RobotConfig = toml::from_str(
            r#"
transport = { kind = "tcp", addr = "127.0.0.1:9000" }
owner = "claw"
max_linear_mm_s = 1000
max_angular_mdeg_s = 180000
max_motion_duration_ms = 10000
lease_duration_ms = 5000
telemetry_timeout_ms = 1000
command_timeout_ms = 1000
"#,
        )
        .expect("robot config without explicit assurance mode should remain readable");

        assert_eq!(config.assurance_mode, RobotAssuranceMode::Guarded);
        assert_eq!(config.protocol_mode, RobotProtocolMode::Auto);
        assert_eq!(config.robot_id, None);
        assert_eq!(config.max_acceleration_mm_s2, None);
        assert_eq!(config.max_deceleration_mm_s2, None);
        assert_eq!(config.max_jerk_mm_s3, None);
        assert_eq!(config.min_clearance_mm, None);
        assert_eq!(config.safety_margin_mm, None);
        assert_eq!(config.max_telemetry_age_ms, None);
        assert_eq!(config.max_device_timestamp_age_ms, None);
        let encoded = toml::to_string(&config).expect("robot config should serialize");
        assert!(!encoded.contains("robot_id"));
        assert!(!encoded.contains("assurance_mode"));
        assert!(!encoded.contains("protocol_mode"));
        assert!(!encoded.contains("max_acceleration_mm_s2"));
        assert!(!encoded.contains("max_deceleration_mm_s2"));
        assert!(!encoded.contains("max_jerk_mm_s3"));
        assert!(!encoded.contains("min_clearance_mm"));
        assert!(!encoded.contains("safety_margin_mm"));
        assert!(!encoded.contains("max_telemetry_age_ms"));
        assert!(!encoded.contains("max_device_timestamp_age_ms"));
    }

    #[test]
    fn explicit_legacy_assurance_mode_is_rejected_with_field_path() {
        let parsed = toml::from_str::<RobotConfig>(
            r#"
transport = { kind = "tcp", addr = "127.0.0.1:9000" }
owner = "claw"
max_linear_mm_s = 1000
max_angular_mdeg_s = 180000
max_motion_duration_ms = 10000
lease_duration_ms = 5000
telemetry_timeout_ms = 1000
command_timeout_ms = 1000
assurance_mode = "legacy"
"#,
        );
        let error = parsed.unwrap_err();
        let message = error.to_string();
        assert!(message.contains("robot.assurance_mode"), "{message}");
        assert!(message.contains("legacy"), "{message}");
    }

    #[test]
    fn robot_identity_cannot_be_changed_by_a_live_patch() {
        assert!(toml::from_str::<RobotConfigPatch>("robot_id = \"another-robot\"").is_err());
    }

    #[test]
    fn guarded_robot_envelope_fields_round_trip_without_affecting_legacy_defaults() {
        let config: RobotConfig = toml::from_str(
            r#"
transport = { kind = "tcp", addr = "127.0.0.1:9000" }
assurance_mode = "guarded"
protocol_mode = "v2"
max_acceleration_mm_s2 = 500
max_deceleration_mm_s2 = 700
max_jerk_mm_s3 = 1200
min_clearance_mm = 600
safety_margin_mm = 100
max_telemetry_age_ms = 200
max_device_timestamp_age_ms = 200
"#,
        )
        .expect("guarded envelope fields should deserialize");

        assert_eq!(config.assurance_mode, RobotAssuranceMode::Guarded);
        assert_eq!(config.protocol_mode, RobotProtocolMode::V2);
        assert_eq!(config.max_acceleration_mm_s2, Some(500));
        assert_eq!(config.max_deceleration_mm_s2, Some(700));
        assert_eq!(config.max_jerk_mm_s3, Some(1200));
        assert_eq!(config.min_clearance_mm, Some(600));
        assert_eq!(config.safety_margin_mm, Some(100));
        assert_eq!(config.max_telemetry_age_ms, Some(200));
        assert_eq!(config.max_device_timestamp_age_ms, Some(200));

        let encoded = toml::to_string(&config).expect("guarded robot config should serialize");
        let decoded: RobotConfig = toml::from_str(&encoded).expect("serialized config should read");
        assert_eq!(decoded, config);
    }

    #[test]
    fn test_config_debug_format() {
        let config = Config::default();
        let debug_str = format!("{:?}", config);

        // Debug 格式应该包含关键字段名
        assert!(debug_str.contains("Config"));
        assert!(debug_str.contains("Claw"));
    }

    #[test]
    fn display_copy_redacts_builtin_and_custom_provider_credentials() {
        let mut config = Config::default();
        config.providers.anthropic.as_mut().unwrap().api_key =
            Some("builtin-display-secret".to_string());
        config.providers.custom.push(CustomProviderConfig {
            name: "private".to_string(),
            display_name: "Private".to_string(),
            base_url: "https://example.invalid".to_string(),
            api_key: Some("custom-display-secret".to_string()),
            model: "model".to_string(),
            api_format: "openai".to_string(),
            enabled: true,
            models: vec![],
        });

        let displayed = toml::to_string(&config.redacted_for_display()).unwrap();
        assert!(!displayed.contains("builtin-display-secret"));
        assert!(!displayed.contains("custom-display-secret"));
        assert_eq!(displayed.matches("[REDACTED]").count(), 2);
        assert_eq!(
            config.providers.anthropic.unwrap().api_key.as_deref(),
            Some("builtin-display-secret")
        );
    }

    #[test]
    fn test_save_overwrites_existing_file() {
        let path = temp_config_path("overwrite");
        cleanup(&path);

        // 先保存默认配置
        let config1 = Config::default();
        config1.save(&path).expect("第一次保存失败");
        assert!(path.exists());

        // 修改配置并再次保存
        let mut config2 = Config::default();
        config2.agent.name = "Overwritten".to_string();
        config2.save(&path).expect("第二次保存失败");

        // 加载并验证是第二次保存的内容
        let loaded = Config::load(&path).expect("加载失败");
        assert_eq!(loaded.agent.name, "Overwritten");

        cleanup(&path);
    }

    #[test]
    fn test_save_retains_previous_config_as_recoverable_preimage() {
        let path = temp_config_path("preimage");
        cleanup(&path);
        let mut before = Config::default();
        before.agent.name = "Before".to_string();
        before.save(&path).unwrap();
        let mut after = before.clone();
        after.agent.name = "After".to_string();
        after.save(&path).unwrap();

        assert_eq!(Config::load(&path).unwrap().agent.name, "After");
        let label = path.file_name().unwrap().to_string_lossy();
        let prefix = format!(".{label}.claw-backup-");
        let backups = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .collect::<Vec<_>>();
        assert_eq!(backups.len(), 1);
        assert_eq!(Config::load(&backups[0]).unwrap().agent.name, "Before");
        cleanup(&path);
    }

    #[test]
    fn load_recovers_from_latest_valid_preimage_without_overwriting_evidence() {
        let path = temp_config_path("recover-preimage");
        cleanup(&path);
        let mut before = Config::default();
        before.agent.name = "Known Good".to_string();
        before.save(&path).unwrap();
        let mut after = before.clone();
        after.agent.name = "Newest".to_string();
        after.save(&path).unwrap();
        std::fs::write(&path, "[agent\ncorrupt = true").unwrap();

        let recovered = Config::load(&path).unwrap();

        assert_eq!(recovered.agent.name, "Known Good");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[agent\ncorrupt = true"
        );
        cleanup(&path);
    }

    #[test]
    fn directory_sync_failure_explicitly_reports_save_error() {
        let path = temp_config_path("dir-sync-fail");
        cleanup(&path);
        let mut before = Config::default();
        before.agent.name = "Before".to_string();
        before.save(&path).unwrap();

        CONFIG_IO_FAIL_ONCE.with(|cell| *cell.borrow_mut() = Some("directory-sync"));
        let mut after = before.clone();
        after.agent.name = "After".to_string();
        let error = after
            .save(&path)
            .expect_err("directory sync failure must be reported, not swallowed");
        let message = error.to_string();
        assert!(
            message.contains("同步配置目录失败"),
            "unexpected error: {message}"
        );
        let visible: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(visible.agent.name, "After");

        // 接缝只消费一次；后续保存恢复正常，不残留常驻故障态。
        let follow_up = before.save(&path);
        assert!(follow_up.is_ok(), "seam must not leak into later saves");
        cleanup(&path);
    }

    #[test]
    fn test_default_path_returns_valid_path() {
        let path = Config::default_path();
        assert!(path.to_string_lossy().contains("claw"));
        assert!(path.to_string_lossy().contains("config.toml"));
    }

    #[test]
    fn test_serialized_toml_contains_expected_sections() {
        let config = Config::default();
        let toml_str = toml::to_string_pretty(&config).expect("序列化失败");

        // 验证 TOML 包含所有主要 section
        assert!(toml_str.contains("[agent]"));
        assert!(toml_str.contains("[providers.anthropic]"));
        assert!(toml_str.contains("[memory]"));
        assert!(toml_str.contains("[security]"));
        assert!(toml_str.contains("[workspace]"));
    }

    // ── Credential leak prevention tests ─────────────────────────────

    #[test]
    fn debug_redacts_api_key() {
        let config = Config {
            providers: ProvidersConfig {
                anthropic: Some(ProviderConfig {
                    api_key: Some("sk-ant-secret-key-12345".to_string()),
                    base_url: None,
                    model: "claude-3".to_string(),
                    enabled: true,
                    api_format: "anthropic".to_string(),
                    display_name: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        let debug = format!("{:?}", config);
        assert!(
            !debug.contains("sk-ant-secret-key-12345"),
            "Debug output must not contain API key value"
        );
        assert!(
            debug.contains("[REDACTED]"),
            "Debug output should contain [REDACTED] marker"
        );
    }

    #[test]
    fn debug_redacts_custom_provider_api_key() {
        let custom = CustomProviderConfig {
            name: "test".to_string(),
            display_name: "Test".to_string(),
            base_url: "https://api.test.com".to_string(),
            api_key: Some("super-secret-key-abcdef".to_string()),
            model: "test-model".to_string(),
            api_format: "openai".to_string(),
            enabled: true,
            models: Vec::new(),
        };

        let debug = format!("{:?}", custom);
        assert!(
            !debug.contains("super-secret-key-abcdef"),
            "Custom provider Debug must not contain API key"
        );
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn debug_shows_none_for_absent_key() {
        let config = Config {
            providers: ProvidersConfig {
                anthropic: Some(ProviderConfig {
                    api_key: None,
                    base_url: None,
                    model: "claude-3".to_string(),
                    enabled: true,
                    api_format: "anthropic".to_string(),
                    display_name: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        let debug = format!("{:?}", config);
        // None api_key should still show as None, not [REDACTED]
        assert!(
            debug.contains("api_key: None") || debug.contains("api_key:\n                None"),
            "None api_key should display as None"
        );
    }

    #[test]
    fn error_messages_do_not_leak_api_keys() {
        let config = Config {
            providers: ProvidersConfig {
                anthropic: Some(ProviderConfig {
                    api_key: Some("sk-ant-api-key-should-not-leak".to_string()),
                    base_url: None,
                    model: "claude-3".to_string(),
                    enabled: true,
                    api_format: "anthropic".to_string(),
                    display_name: None,
                }),
                ..Default::default()
            },
            ..Default::default()
        };

        // Config save/load round-trip should not leak in error messages
        let path = temp_config_path("redact_roundtrip");
        cleanup(&path);
        config.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();

        // The loaded config Debug should also redact
        let debug = format!("{:?}", loaded);
        assert!(!debug.contains("sk-ant-api-key-should-not-leak"));
        cleanup(&path);
    }

    #[test]
    fn test_strict_layered_load() {
        let global_path = temp_config_path("global_fallback.toml");
        let local_path = temp_config_path("local_fallback.toml");
        cleanup(&global_path);
        cleanup(&local_path);

        // 1. 全局配置：修改模型名称为 gpt-3
        let global_content = r#"
[agent]
model = "gpt-3"
"#;
        std::fs::write(&global_path, global_content).unwrap();

        // 2. 局部配置：修改 agent 温度为 0.99
        let local_content = r#"
[agent]
temperature = 0.99
"#;
        std::fs::write(&local_path, local_content).unwrap();

        // 3. 执行合并加载
        let merged = Config::try_load_with_fallback(&local_path, &global_path).unwrap();
        assert_eq!(merged.agent.model, "gpt-3");
        assert_eq!(merged.agent.temperature, 0.99);

        cleanup(&global_path);
        cleanup(&local_path);
    }

    #[test]
    fn sparse_patch_preserves_layer_shape_and_never_serializes_runtime_credentials() {
        let path = temp_config_path("sparse_patch.toml");
        cleanup(&path);
        std::fs::write(
            &path,
            "[security]\npolicy_mode = 'read_only'\n[gui]\nfont_size = 13\n",
        )
        .unwrap();
        let mut merged = Config::default();
        merged.providers.anthropic.as_mut().unwrap().api_key =
            Some("keyring-sentinel-must-not-be-written".to_string());
        let patch = ConfigPatch {
            agent: Some(AgentConfigPatch {
                model: Some("  gpt-4.1-mini  ".to_string()),
                stream: Some(false),
                ..Default::default()
            }),
            tui: Some(TuiConfigPatch {
                theme: Some("dark".to_string()),
                show_timestamps: Some(true),
                compact_mode: None,
            }),
            gui: Some(GuiConfigPatch {
                font_size: Some(16),
                sidebar_width: Some(300),
                locale: None,
                theme: None,
                show_timestamps: None,
                compact_mode: None,
            }),
            ..Default::default()
        };

        let candidate = merged.patched(&patch).unwrap();
        assert_eq!(candidate.agent.model, "gpt-4.1-mini");
        let capacity_patch = ConfigPatch {
            agent: Some(AgentConfigPatch {
                max_concurrent_runs: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        };
        let capacity_candidate = merged.patched(&capacity_patch).unwrap();
        assert_eq!(capacity_candidate.agent.max_concurrent_runs, 2);
        Config::save_patch(&path, &patch).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("policy_mode = \"read_only\""));
        assert!(content.contains("model = \"gpt-4.1-mini\""));
        assert!(!content.contains("keyring-sentinel-must-not-be-written"));
        assert!(!content.contains("[providers"));
        assert!(!content.contains("temperature"));

        Config::save_patch(
            &path,
            &ConfigPatch {
                gui: Some(GuiConfigPatch {
                    font_size: Some(17),
                    sidebar_width: None,
                    locale: None,
                    theme: None,
                    show_timestamps: None,
                    compact_mode: None,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let parent = path.parent().unwrap();
        let label = path.file_name().unwrap().to_string_lossy();
        let backup_prefix = format!(".{label}.claw-backup-");
        for backup in std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&backup_prefix))
            })
        {
            assert!(
                !std::fs::read_to_string(backup)
                    .unwrap()
                    .contains("keyring-sentinel-must-not-be-written")
            );
        }
        cleanup(&path);
    }

    #[test]
    fn config_patch_rejects_unknown_and_out_of_range_values() {
        assert!(toml::from_str::<ConfigPatch>("unexpected = true").is_err());
        assert!(
            Config::default()
                .patched(&ConfigPatch {
                    gui: Some(GuiConfigPatch {
                        font_size: Some(25),
                        sidebar_width: None,
                        locale: None,
                        theme: None,
                        show_timestamps: None,
                        compact_mode: None,
                    }),
                    ..Default::default()
                })
                .is_err()
        );
        assert!(
            Config::default()
                .patched(&ConfigPatch {
                    tui: Some(TuiConfigPatch {
                        theme: Some("surprise".to_string()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .is_err()
        );
        for patch in [
            AgentConfigPatch {
                top_p: Some(1.1),
                ..Default::default()
            },
            AgentConfigPatch {
                frequency_penalty: Some(-2.1),
                ..Default::default()
            },
            AgentConfigPatch {
                stop_sequences: Some(vec!["a".to_string(); 5]),
                ..Default::default()
            },
            AgentConfigPatch {
                stop_sequences: Some(vec![String::new()]),
                ..Default::default()
            },
            AgentConfigPatch {
                max_retries: Some(11),
                ..Default::default()
            },
            AgentConfigPatch {
                max_concurrent_runs: Some(0),
                ..Default::default()
            },
        ] {
            assert!(
                Config::default()
                    .patched(&ConfigPatch {
                        agent: Some(patch),
                        ..Default::default()
                    })
                    .is_err()
            );
        }
    }

    #[test]
    fn robot_envelope_patch_is_explicitly_restart_required_and_not_persisted() {
        let patch: ConfigPatch = toml::from_str(
            r#"
[robot]
max_acceleration_mm_s2 = 500
max_deceleration_mm_s2 = 700
max_jerk_mm_s3 = 1200
min_clearance_mm = 600
safety_margin_mm = 100
max_telemetry_age_ms = 200
max_device_timestamp_age_ms = 200
"#,
        )
        .expect("robot envelope patch should parse as a sparse patch");

        assert_eq!(
            Config::default().patched(&patch).unwrap_err().to_string(),
            "Configuration error: robot envelope changes require a restart; live patch is unsupported"
        );
        assert!(toml::from_str::<ConfigPatch>("[robot]\nassurance_mode = 'guarded'\n").is_err());
    }

    #[test]
    fn workspace_patch_normalizes_and_keeps_active_root_managed() {
        let base = std::env::temp_dir().join(format!(
            "claw-config-workspaces-{}",
            NEXT_CONFIG_TRANSACTION.fetch_add(1, Ordering::Relaxed)
        ));
        let first = base.join("first");
        let second = base.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let patched = Config::default()
            .patched(&ConfigPatch {
                workspace: Some(WorkspaceConfigPatch {
                    root: Some(second.clone()),
                    managed_roots: Some(vec![first.clone(), second.clone()]),
                }),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(patched.workspace.root, second.canonicalize().unwrap());
        assert!(
            patched
                .workspace
                .managed_roots
                .contains(&first.canonicalize().unwrap())
        );
        assert!(
            patched
                .workspace
                .managed_roots
                .contains(&patched.workspace.root)
        );
        std::fs::remove_dir_all(base).ok();
    }

    #[test]
    fn standard_paths_prefers_existing_project_layer_for_writes() {
        let root = std::env::temp_dir().join(format!(
            "claw-config-layers-{}",
            NEXT_CONFIG_TRANSACTION.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join(".claw")).unwrap();
        let paths = Config::standard_paths(&root);
        assert_eq!(paths.local, root.join(".claw").join("config.toml"));
        assert_eq!(paths.write_target(), paths.global.as_path());
        std::fs::write(&paths.local, "[agent]\nmodel='local'\n").unwrap();
        assert_eq!(paths.write_target(), paths.local.as_path());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn missing_primary_keeps_project_layer_active_via_verified_preimage() {
        let root = std::env::temp_dir().join(format!(
            "claw-config-preimage-layer-{}",
            NEXT_CONFIG_TRANSACTION.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let local = root.join("config.toml");
        let backup = root.join(".config.toml.claw-backup-99999999999999999999");
        let global = root.join("global.toml");
        std::fs::write(&backup, "[security]\npolicy_mode = 'read_only'\n").unwrap();

        let paths = Config::standard_paths(&root);
        assert_eq!(paths.local, local);
        assert_eq!(paths.write_target(), local.as_path());
        let loaded = Config::try_load_with_fallback(&local, &global).unwrap();
        assert_eq!(loaded.security.policy_mode, "read_only");

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn layered_load_skips_type_invalid_primary_for_valid_preimage() {
        let root = std::env::temp_dir().join(format!(
            "claw-config-typed-preimage-{}",
            NEXT_CONFIG_TRANSACTION.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let local = root.join("config.toml");
        let backup = root.join(".config.toml.claw-backup-99999999999999999999");
        std::fs::write(&local, "[agent]\nmax_tokens = 'not-a-number'\n").unwrap();
        std::fs::write(&backup, "[agent]\nmodel = 'recovered-model'\n").unwrap();

        let loaded = Config::try_load_with_fallback(&local, &root.join("missing-global.toml"))
            .expect("valid typed preimage should recover the layer");
        assert_eq!(loaded.agent.model, "recovered-model");

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn strict_fallback_rejects_invalid_existing_config() {
        let global_path = temp_config_path("invalid_global_fallback.toml");
        let local_path = temp_config_path("missing_local_fallback.toml");
        cleanup(&global_path);
        cleanup(&local_path);
        std::fs::write(&global_path, "[security\npolicy_mode = 'read_only'").unwrap();

        let result = Config::try_load_with_fallback(&local_path, &global_path);

        assert!(result.is_err());
        cleanup(&global_path);
    }
}
