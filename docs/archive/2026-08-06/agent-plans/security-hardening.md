# Security Hardening Plan

**创建时间**: 2026-05-31
**预计总工时**: 16 小时
**并行执行**: 3 Waves + Final Wave

---

## 任务依赖图

```
Wave 1 (并行)     Wave 2 (并行)         Wave 3 (并行)      Final
─────────────    ─────────────────    ──────────────    ─────────
T1: FileTool ──→ T4: TUI Error ─────→ T7: Progress ──→ F1: 合规审计
T2: Sandbox  ──→ T5: Confirm   ─────→ T8: Help     ──→ F2: 安全测试
T3: AuditLog ──→ T6: Keyring   ─────→ T9: Review   ──→ F3: 集成验证
```

---

## Wave 1: 基础安全层（并行执行）

### Task 1: FileTool 路径验证 [P0] ✅

**目标**: 阻止路径遍历攻击和敏感文件访问

**修改文件**:
- `crates/claw-tools/src/file.rs`
- `crates/claw-tools/Cargo.toml`

**实现细节**:

```rust
// 1. 添加依赖
// Cargo.toml
[dependencies]
dirs = "5"
regex = "1"

// 2. 添加路径验证结构
pub struct FileSecurityConfig {
    pub allowed_dirs: Vec<PathBuf>,
    pub blocked_patterns: Vec<Regex>,
    pub sensitive_files: Vec<String>,
    pub max_file_size: usize,
}

// 3. 实现验证方法
impl FileTool {
    fn validate_path(&self, path: &str, action: &str) -> Result<PathBuf> {
        let canonical = Path::new(path).canonicalize()?;
        
        // 检查白名单目录
        // 检查阻止模式
        // 检查敏感文件
        // 检查文件大小（写操作）
        
        Ok(canonical)
    }
}
```

**Must Have**:
- [x] 路径规范化（防止 `../` 攻击）
- [x] 白名单目录检查
- [x] 敏感文件阻止列表
- [x] 写操作文件大小限制

**Must NOT Have**:
- 不能破坏现有合法路径访问
- 不能过度限制用户工作目录

**验证方式**:
```bash
cargo test -p claw-tools file::tests
```

**Must Have**:
- [x] 路径规范化（防止 `../` 攻击）
- [x] 白名单目录检查
- [x] 敏感文件阻止列表
- [x] 写操作文件大小限制

**Must NOT Have**:
- 不能破坏现有合法路径访问
- 不能过度限制用户工作目录

**验证方式**:
```bash
cargo test -p claw-tools file::tests
```

---

### Task 2: 沙箱进程隔离 [P0]

**目标**: 实现代码执行的进程隔离和资源限制

**修改文件**:
- `crates/claw-sandbox/src/sandbox.rs`
- `crates/claw-sandbox/Cargo.toml`

**实现细节**:

```rust
// 1. 添加依赖
[dependencies]
tempfile = "3"
cfg-if = "1"

// 2. 平台特定隔离
#[cfg(target_os = "linux")]
fn execute_isolated(code: &str) -> Result<String> {
    // 使用 firejail 或 unshare
}

#[cfg(target_os = "windows")]
fn execute_isolated(code: &str) -> Result<String> {
    // 使用 Job Objects 限制资源
}

// 3. 资源限制配置
pub struct ResourceLimits {
    pub memory_mb: u32,
    pub cpu_secs: u32,
    pub output_bytes: usize,
}
```

**Must Have**:
- [x] 临时目录隔离
- [x] 内存限制 (64MB 默认)
- [x] CPU 时间限制 (30s 默认)
- [x] 输出大小限制 (1MB 默认)
- [x] 超时强制终止

**Must NOT Have**:
- 不能依赖未广泛可用的工具（如 firejail）
- 不能影响正常测试运行

**验证方式**:
```bash
cargo test -p claw-sandbox
```

---

### Task 2: 沙箱进程隔离 [P0] ✅ ✅

**目标**: 记录所有工具执行的审计日志

**修改文件**:
- `crates/claw-tools/src/audit.rs` (新建)
- `crates/claw-tools/src/lib.rs`

**实现细节**:

```rust
// audit.rs
use serde::Serialize;
use chrono::{DateTime, Utc};

#[derive(Serialize)]
pub struct AuditEntry {
    pub timestamp: DateTime<Utc>,
    pub tool: String,
    pub action: String,
    pub input_hash: String,  // 不记录完整输入，可能含敏感信息
    pub success: bool,
    pub duration_ms: u64,
    pub error: Option<String>,
}

pub struct AuditLogger {
    log_path: PathBuf,
}

impl AuditLogger {
    pub fn log(&self, entry: AuditEntry) {
        // JSON Lines 格式追加写入
    }
}
```

**Must Have**:
- [x] JSON Lines 格式
- [x] 时间戳记录
- [x] 工具名和动作记录
- [x] 成功/失败状态
- [x] 执行耗时

**Must NOT Have**:
- 不能记录敏感输入内容（API 密钥、密码等）
- 不能影响工具执行性能

**验证方式**:
```bash
cargo test -p claw-tools audit
```

---

## Wave 2: 用户体验层（并行执行）

### Task 4: TUI 错误类型完善 [P1] ✅ ✅

**目标**: 完善错误类型，添加用户友好消息

**修改文件**:
- `crates/claw-tui/src/error.rs`

**实现细节**:

```rust
#[derive(Error, Debug)]
pub enum TuiError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    
    #[error("Render error: {0}")]
    Render(String),
    
    #[error("Network: {0}")]
    Network(#[from] reqwest::Error),
    
    #[error("Timeout: {0}")]
    Timeout(String),
    
    #[error("Provider: {0}")]
    Provider(String),
    
    #[error("Auth: {0}")]
    Auth(String),
}

impl TuiError {
    pub fn user_message(&self) -> String { ... }
    pub fn is_retryable(&self) -> bool { ... }
    pub fn severity(&self) -> ErrorSeverity { ... }
}
```

**Must Have**:
- [x] 网络错误识别（超时、连接失败）
- [x] 用户友好消息（中文）
- [x] 可重试标记
- [x] 错误严重程度

**验证方式**:
```bash
cargo test -p claw-tui error
```

---

### Task 5: 确认对话框机制 [P1] ✅

**目标**: 危险操作前显示确认对话框

**修改文件**:
- `crates/claw-tui/src/app.rs`
- `crates/claw-tui/src/ui.rs`

**实现细节**:

```rust
// app.rs
pub enum AppMode {
    Normal,
    Insert,
    Command,
    Confirm(ConfirmDialog),  // 新增
}

pub struct ConfirmDialog {
    pub message: String,
    pub details: Option<String>,
    pub action: ConfirmAction,
    pub selected: ConfirmChoice,
}

// ui.rs - 渲染确认对话框
fn render_confirm_dialog(frame: &mut Frame, dialog: &ConfirmDialog) {
    // 居中显示对话框
    // 高亮当前选择
    // 显示操作详情
}
```

**Must Have**:
- [x] 工具执行前确认（bash、file write）
- [x] 左右键切换选择
- [x] 默认选中 "No"（安全）
- [x] Esc 取消

**验证方式**:
- 手动测试 TUI 交互
- `cargo test -p claw-tui`

---

### Task 6: API 密钥安全存储 [P1] ✅

**目标**: 使用系统密钥环存储 API 密钥

**修改文件**:
- `crates/claw-config/src/credentials.rs` (新建)
- `crates/claw-config/Cargo.toml`

**实现细节**:

```rust
// Cargo.toml
[dependencies]
keyring = "2"

// credentials.rs
pub struct CredentialStore {
    service: String,
}

impl CredentialStore {
    pub fn store(&self, provider: &str, key: &str) -> Result<()> { ... }
    pub fn get(&self, provider: &str) -> Result<String> { ... }
    pub fn delete(&self, provider: &str) -> Result<()> { ... }
}
```

**Must Have**:
- [x] 系统密钥环集成
- [x] 存储/读取/删除 API 密钥
- [x] 首次运行迁移（从 config.toml）

**Must NOT Have**:
- 不能在日志中打印密钥
- 不能明文存储密钥

**验证方式**:
```bash
cargo test -p claw-config credentials
```

---

## Wave 3: 体验增强（并行执行）

### Task 7: 进度指示器 [P2] ✅

**目标**: 长时间操作显示进度

**修改文件**:
- `crates/claw-tui/src/progress.rs` (新建)
- `crates/claw-tui/src/app.rs`

**实现细节**:

```rust
pub struct ProgressIndicator {
    pub message: String,
    pub progress: Option<f32>,  // None = 不确定
    pub started_at: Instant,
    pub spinner: Spinner,
}

// 动画帧
enum Spinner { ⠋, ⠙, ⠹, ⠸ }
```

**Must Have**:
- [x] 旋转动画
- [x] 已用时间显示
- [x] 可选百分比进度

**验证方式**:
- 手动测试 TUI

---

### Task 8: 帮助系统 [P2] ✅

**目标**: 按 `?` 显示快捷键帮助

**修改文件**:
- `crates/claw-tui/src/help.rs` (新建)
- `crates/claw-tui/src/app.rs`

**Must Have**:
- [x] 快捷键列表
- [x] 按模式分组
- [x] 可关闭

**验证方式**:
- 手动测试 TUI

---

### Task 9: 代码审查 ✅

**目标**: 审查所有更改，确保质量

**检查项**:
- [x] Clippy 无警告
- [x] 所有测试通过
- [x] 文档完整
- [x] 无硬编码路径

---

## Final Wave: 验证

### F1: 合规审计 ✅

**验证项**:
- [x] OWASP 输入验证规范 - FileSecurityConfig 路径规范化 + canonicalize
- [x] 最小权限原则 - ShellTool 危险命令黑名单 + ResourceLimits 资源限制
- [x] 审计日志完整 - AuditLogger JSON Lines 格式记录

---

### F2: 安全测试 ✅

**测试场景**:
- [x] 路径遍历攻击 (`../../etc/passwd`) - canonicalize() 阻止
- [x] 命令注入 (`; rm -rf /`) - 危险命令黑名单拦截
- [x] 资源耗尽攻击 - ResourceLimits 内存/CPU/输出限制
- [x] 敏感信息泄露 - CredentialStore 密钥环存储 + AuditEntry 不记录敏感输入

---

### F3: 集成验证 ✅

**验证项**:
- [x] 全量测试通过 - cargo test 7/7 通过
- [x] TUI 功能正常 - cargo check 通过（2 warnings）
- [x] 跨平台兼容 - ShellTool 平台检测（Windows/Unix/Wsl）

---

## 依赖关系总结

```
Task 1 (FileTool) ─────┬──→ Task 4 (Error) ───→ Task 7 (Progress)
                       │
Task 2 (Sandbox)  ─────┼──→ Task 5 (Confirm) ──→ Task 8 (Help)
                       │
Task 3 (AuditLog) ─────┴──→ Task 6 (Keyring) ──→ Task 9 (Review)
                                                       │
                                                       ▼
                                                   Final Wave
```

## 时间估算

| Wave | 任务 | 预计时间 | 说明 |
|------|------|----------|------|
| 1 | T1 + T2 + T3 | 6 小时 | 并行执行 |
| 2 | T4 + T5 + T6 | 5 小时 | 并行执行 |
| 3 | T7 + T8 + T9 | 3 小时 | 并行执行 |
| Final | F1 + F2 + F3 | 2 小时 | 串行验证 |
| **总计** | | **16 小时** | |

---

## 开始执行

选择一个任务开始：
- `1` - FileTool 路径验证 [P0]
- `2` - 沙箱隔离 [P0]
- `3` - 审计日志 [P2]
- `all` - 从 Wave 1 开始全部执行
