# Pedantic警告与硬编码修复执行计划

## 执行状态
- Wave 1任务：2/4完成（URL常量、Content-Type常量分析完成）
- 失败任务：#[must_use]属性、# Panics文档（模型不可用）
- 需要：直接执行剩余任务

---

## 任务1: 添加Content-Type常量（已分析，待执行）

### 修改文件
1. `crates/claw-config/src/constants.rs` - 添加常量
2. `crates/claw-providers/src/anthropic.rs` - 替换3处硬编码
3. `crates/claw-providers/src/openai.rs` - 替换2处硬编码

### 常量定义
```rust
// 在constants.rs末尾添加
pub const HEADER_CONTENT_TYPE: &str = "Content-Type";
pub const CONTENT_TYPE_JSON: &str = "application/json";
```

### 替换规则
- anthropic.rs:142,227,267: `.header("content-type", "application/json")` → `.header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)`
- openai.rs:157,226: `.header("Content-Type", "application/json")` → `.header(HEADER_CONTENT_TYPE, CONTENT_TYPE_JSON)`

---

## 任务2: 提取URL常量（已分析，待执行）

### 修改文件
1. `src/main.rs` - 添加use语句，替换4处硬编码

### 替换规则
- main.rs:201,672: `"https://api.anthropic.com"` → `ANTHROPIC_BASE_URL`
- main.rs:214: `"https://api.openai.com/v1"` → `OPENAI_BASE_URL`
- main.rs:685: `"https://api.openai.com"` → 需要决策（是否添加新常量）

---

## 任务3: 添加#[must_use]属性（123处）

### 执行策略
使用`cargo clippy --fix`自动修复：
```bash
cargo clippy --fix --allow-dirty -- -W clippy::must_use_candidate
```

### 如果自动修复失败，手动添加：
```rust
#[must_use]
pub fn function_name(...) -> ReturnType {
```

---

## 任务4: 添加# Panics文档（18处）

### 执行策略
1. 获取警告列表：`cargo clippy -- -W clippy::missing_panics_doc`
2. 为每个函数添加文档：
```rust
/// 函数说明
///
/// # Panics
///
/// 如果[条件]，此函数会panic。
```

---

## 任务5: 修复其他Pedantic警告（25处）

### 警告类型
- match_same_arms (4处)
- format_push_string (4处)
- wildcard_imports (2处)
- map_unwrap_or (3处)
- 其他 (12处)

### 执行策略
逐个修复，每个修复后测试验证。

---

## 验证检查清单

- [ ] `cargo clippy -- -W clippy::pedantic` 警告 <20
- [ ] `grep -rn "application/json" crates/` 无硬编码
- [ ] `grep -rn "https://api\." src/main.rs` 无硬编码
- [ ] `cargo test --workspace` 全部通过
- [ ] `cargo fmt -- --check` 无差异
- [ ] `cargo doc --no-deps` 无警告

---

## 委托计划

### Wave 1: 常量提取（并行）
- 任务A: Content-Type常量提取
- 任务B: URL常量提取

### Wave 2: 文档和属性（并行）
- 任务C: #[must_use]属性添加
- 任务D: # Panics文档添加

### Wave 3: 其他警告（串行）
- 任务E: 其他Pedantic警告修复

### Wave 4: 最终验证
- 任务F: Momus审查
