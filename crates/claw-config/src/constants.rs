//! 默认配置常量
//!
//! 集中管理所有硬编码的默认值，便于维护和修改

/// 默认模型名称
pub const DEFAULT_MODEL: &str = "claude-3-5-sonnet-20241022";

/// 默认温度参数
pub const DEFAULT_TEMPERATURE: f32 = 0.7;

/// 默认最大token数
pub const DEFAULT_MAX_TOKENS: u32 = 4096;

/// 默认最大记忆条目数
pub const DEFAULT_MAX_ENTRIES: usize = 10000;

/// 默认嵌入向量维度
pub const DEFAULT_EMBEDDING_DIMENSIONS: usize = 384;

/// 默认阻止的系统路径
pub const DEFAULT_BLOCKED_PATHS: &[&str] = &["/etc", "/sys", "/proc"];

/// 默认允许的命令
pub const DEFAULT_ALLOWED_COMMANDS: &[&str] = &["ls", "cat", "grep", "find"];

/// 默认阻止的命令
pub const DEFAULT_BLOCKED_COMMANDS: &[&str] = &["rm -rf /", "mkfs", "dd"];

/// 默认Agent名称
pub const DEFAULT_AGENT_NAME: &str = "Claw";

/// 默认记忆后端
pub const DEFAULT_MEMORY_BACKEND: &str = "sqlite";

/// 默认记忆文件路径
pub const DEFAULT_MEMORY_PATH: &str = "memory.db";

/// 默认工作区根目录
pub const DEFAULT_WORKSPACE_ROOT: &str = ".";

/// 默认记忆目录
pub const DEFAULT_MEMORY_DIR: &str = "memory";

/// 默认日志目录
pub const DEFAULT_LOGS_DIR: &str = "logs";

/// 默认临时目录
pub const DEFAULT_TEMP_DIR: &str = "tmp";

pub const HTTP_REQUEST_TIMEOUT_SECS: u64 = 30;
pub const HTTP_CONNECT_TIMEOUT_SECS: u64 = 10;

/// 默认最大响应体大小（10MB）
pub const MAX_RESPONSE_SIZE_BYTES: usize = 10 * 1024 * 1024;

/// Anthropic API 基础 URL
pub const ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";

/// Anthropic API 版本
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// `OpenAI` API 基础 URL
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// `OpenAI` API 基础 URL (无版本路径)
pub const OPENAI_BASE_URL_NO_VERSION: &str = "https://api.openai.com";

/// Ollama API 默认地址
pub const OLLAMA_DEFAULT_URL: &str = "http://localhost:11434";

/// Telegram API URL 模板
pub const TELEGRAM_API_URL_TEMPLATE: &str = "https://api.telegram.org/bot{}";

/// HTTP Content-Type header name
pub const HEADER_CONTENT_TYPE: &str = "Content-Type";

/// JSON content type value
pub const CONTENT_TYPE_JSON: &str = "application/json";

/// HTTP header for rate-limit retry timing (used by all LLM providers)
pub const RETRY_AFTER_HEADER: &str = "Retry-After";

// ──────────────────── Retry / Backoff Constants ────────────────────

/// Maximum jitter fraction for exponential backoff (±25%)
pub const BACKOFF_JITTER_FRACTION: u32 = 4;

/// Default base backoff delay in milliseconds
pub const DEFAULT_RETRY_BASE_DELAY_MS: u64 = 1000;

// ──────────────────── Embedded Device Constants ────────────────────

/// Embedded: 最大记忆条目数（资源受限设备用更小的值）
pub const EMBEDDED_MAX_MEMORY_ENTRIES: usize = 500;

/// Embedded: 最大并发会话数
pub const EMBEDDED_MAX_SESSIONS: usize = 16;

/// Embedded: 最大 token 数（减少内存占用）
pub const EMBEDDED_MAX_TOKENS: u32 = 2048;

/// Embedded: HTTP 请求超时（更短）
pub const EMBEDDED_HTTP_TIMEOUT_SECS: u64 = 15;

/// Embedded: 最大响应体大小（1MB，节省内存）
pub const EMBEDDED_MAX_RESPONSE_SIZE_BYTES: usize = 1024 * 1024;

/// Embedded: 会话过期时间（秒）
pub const EMBEDDED_SESSION_EXPIRY_SECS: u64 = 1800;

/// Embedded: 默认温度（更确定性的输出，减少重试）
pub const EMBEDDED_DEFAULT_TEMPERATURE: f32 = 0.3;

/// Embedded: 上下文窗口大小（减少内存占用）
pub const EMBEDDED_CONTEXT_WINDOW: usize = 4096;

/// Embedded: tokio worker 线程数（限制 CPU 和内存占用）
pub const EMBEDDED_TOKIO_WORKER_THREADS: usize = 2;

/// Embedded: 最大并发 HTTP 请求数
pub const EMBEDDED_MAX_CONCURRENT_REQUESTS: usize = 4;

/// Embedded: 流式响应缓冲区大小（字节，减少内存占用）
pub const EMBEDDED_STREAM_BUFFER_SIZE: usize = 4096;

/// Embedded: `SQLite` 连接池大小
pub const EMBEDDED_SQLITE_POOL_SIZE: u32 = 2;

/// Embedded: 日志级别（embedded 模式使用 warn 减少开销）
pub const EMBEDDED_LOG_LEVEL: &str = "warn";

/// Embedded: 默认 embedding 维度（更小，节省内存）
pub const EMBEDDED_EMBEDDING_DIMENSIONS: usize = 128;

/// Embedded: 最大 tool 调用并发数
pub const EMBEDDED_MAX_TOOL_CONCURRENCY: usize = 2;

/// Embedded: 单轮最大 tool 调用数
pub const EMBEDDED_MAX_TOOL_CALLS_PER_TURN: usize = 4;

/// Embedded: 命令历史最大条数
pub const EMBEDDED_MAX_HISTORY: usize = 50;
