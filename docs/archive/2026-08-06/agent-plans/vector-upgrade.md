# 向量模型升级与测试链改进

## TL;DR

> **快速摘要**: 将占位符向量嵌入替换为 fastembed 真实模型，并将测试改进为用户动态调用测试链
> 
> **交付物**:
> - 使用 fastembed 的真实向量嵌入系统
> - 端到端测试链，模拟真实用户场景
> - 更新的依赖配置
> 
> **预估工作量**: Medium
> **并行执行**: YES - 2 waves
> **关键路径**: Task 1 → Task 2 → Task 3 → Task 4

---

## Context

### Original Request
用户要求：
1. 使用轻量高效的向量模型替换当前的占位符实现
2. 将测试修改为更真实的用户动态调用测试链

### Interview Summary
**关键讨论**:
- 当前 `vector.rs` 使用简单的字节哈希生成嵌入，不是真实的语义嵌入
- 测试使用硬编码向量，不反映真实场景
- 需要使用本地运行的嵌入模型，避免 API 调用

**研究发现**:
- fastembed 是轻量高效的 Rust 嵌入库
- 支持多种预训练模型（BAAI/bge-small-en-v1.5 等）
- 本地运行，无需网络，性能优秀

### Metis Review
**识别的差距**（已解决）:
- 模型缓存策略：使用 fastembed 默认缓存
- 测试场景设计：设计了三个层次的测试链

---

## Work Objectives

### Core Objective
将向量嵌入系统从占位符实现升级为真实的 fastembed 模型，并改进测试为端到端测试链。

### Concrete Deliverables
- 更新 `vector.rs` 使用 fastembed 生成嵌入
- 更新 `semantic.rs` 使用新的嵌入系统
- 创建端到端测试链文件 `tests/vector_chain.rs`
- 更新 `Cargo.toml` 依赖

### Definition of Done
- [ ] `cargo build` 成功编译
- [ ] `cargo test` 所有测试通过
- [ ] 向量嵌入是真实的语义嵌入（非哈希）
- [ ] 测试链模拟真实用户场景

### Must Have
- 使用 fastembed 库
- 支持中文和英文文本嵌入
- 测试链包含向量生成、语义搜索、端到端场景

### Must NOT Have (Guardrails)
- 不修改 API trait 定义
- 不修改 SQLite 存储层
- 不添加网络依赖（本地模型）

---

## Verification Strategy

### Test Decision
- **Infrastructure exists**: YES
- **Automated tests**: YES (Tests-after)
- **Framework**: cargo test
- **测试策略**: 端到端测试链

### QA Policy
每个任务必须包含可执行的 QA 场景。
证据保存到 `.sisyphus/evidence/task-{N}-{scenario-slug}.{ext}`。

---

## Execution Strategy

### Parallel Execution Waves

```
Wave 1 (Start Immediately - 依赖更新):
├── Task 1: 更新 Cargo.toml 依赖 [quick]

Wave 2 (After Wave 1 - 核心实现):
├── Task 2: 更新 vector.rs 使用 fastembed [unspecified-high]
├── Task 3: 更新 semantic.rs 使用新嵌入 [unspecified-high]
├── Task 4: 创建端到端测试链 [unspecified-high]

Wave FINAL (After ALL tasks):
├── Task F1: 编译和测试验证 [quick]

Critical Path: Task 1 → Task 2 → Task 3 → Task 4 → F1
Parallel Speedup: ~50% faster than sequential
Max Concurrent: 3 (Wave 2)
```

### Dependency Matrix
- **1**: - - 2, 3, 4
- **2**: 1 - 3, 4
- **3**: 1, 2 - 4
- **4**: 1, 2, 3 - F1

---

## TODOs

- [x] 1. 更新 Cargo.toml 依赖

  **What to do**:
  - 在 `crates/claw-memory/Cargo.toml` 中添加 fastembed 依赖
  - 确保版本兼容性

  **Must NOT do**:
  - 不修改其他 crate 的依赖

  **Recommended Agent Profile**:
  - **Category**: `quick`
    - Reason: 简单的依赖添加任务
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 1 (单独)
  - **Blocks**: Tasks 2, 3, 4
  - **Blocked By**: None

  **References**:
  - `crates/claw-memory/Cargo.toml` - 当前依赖配置
  - `Cargo.toml` - workspace 依赖配置

  **Acceptance Criteria**:
  - [ ] fastembed 依赖已添加到 Cargo.toml
  - [ ] `cargo check` 通过

  **QA Scenarios**:

  ```
  Scenario: 依赖添加验证
    Tool: Bash
    Preconditions: 无
    Steps:
      1. 运行 `cargo check -p claw-memory`
      2. 验证输出无错误
    Expected Result: 编译成功
    Evidence: .sisyphus/evidence/task-1-dep-check.txt
  ```

  **Commit**: YES
  - Message: `feat(memory): add fastembed dependency`
  - Files: `crates/claw-memory/Cargo.toml`

- [x] 2. 更新 vector.rs 使用 fastembed

  **What to do**:
  - 替换 `generate_embedding()` 函数使用 fastembed
  - 添加 EmbeddingModel 初始化和缓存
  - 更新 VectorIndex 使用新的嵌入生成
  - 保持 API 兼容性

  **Must NOT do**:
  - 不修改 VectorIndex 的公共 API
  - 不修改 cosine_similarity 函数

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要理解 fastembed API 并正确集成
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 2 (依赖 Task 1)
  - **Blocks**: Tasks 3, 4
  - **Blocked By**: Task 1

  **References**:
  - `crates/claw-memory/src/vector.rs` - 当前实现
  - fastembed-rs 官方文档 - API 参考
  - 示例代码：
    ```rust
    use fastembed::{TextEmbedding, InitOptions};
    
    let mut model = TextEmbedding::try_new(
        InitOptions::new("BAAI/bge-small-en-v1.5".parse().unwrap())
    )?;
    
    let documents = vec!["Hello, World!", "This is a test"];
    let embeddings = model.embed(documents, None)?;
    // embeddings[0].len() == 384
    ```

  **Acceptance Criteria**:
  - [ ] `generate_embedding()` 使用 fastembed
  - [ ] 向量维度正确（384 维）
  - [ ] `cargo test -p claw-memory` 通过

  **QA Scenarios**:

  ```
  Scenario: 向量生成验证
    Tool: Bash
    Preconditions: fastembed 模型已下载
    Steps:
      1. 运行 `cargo test -p claw-memory test_generate_embedding`
      2. 验证向量维度为 384
      3. 验证向量已归一化
    Expected Result: 测试通过，向量维度正确
    Evidence: .sisyphus/evidence/task-2-embedding-test.txt
  ```

  **Commit**: YES
  - Message: `feat(memory): integrate fastembed for vector embeddings`
  - Files: `crates/claw-memory/src/vector.rs`

- [x] 3. 更新 semantic.rs 使用新嵌入

  **What to do**:
  - 更新 SemanticSearch 使用新的 generate_embedding
  - 确保混合搜索（向量 + TF-IDF）正常工作
  - 更新测试使用真实嵌入

  **Must NOT do**:
  - 不修改 TF-IDF 算法
  - 不修改混合搜索权重逻辑

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要理解语义搜索逻辑
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 2 (依赖 Task 2)
  - **Blocks**: Task 4
  - **Blocked By**: Tasks 1, 2

  **References**:
  - `crates/claw-memory/src/semantic.rs` - 当前实现
  - Task 2 的实现 - 新的 generate_embedding

  **Acceptance Criteria**:
  - [ ] SemanticSearch 使用 fastembed 嵌入
  - [ ] 语义搜索结果更准确
  - [ ] `cargo test -p claw-memory` 通过

  **QA Scenarios**:

  ```
  Scenario: 语义搜索验证
    Tool: Bash
    Preconditions: fastembed 模型已下载
    Steps:
      1. 运行 `cargo test -p claw-memory test_semantic_search_basic`
      2. 验证搜索结果按相关性排序
      3. 验证 "Rust programming" 查询返回 Rust 相关文档
    Expected Result: 测试通过，搜索结果准确
    Evidence: .sisyphus/evidence/task-3-semantic-test.txt
  ```

  **Commit**: YES
  - Message: `feat(memory): update semantic search with fastembed`
  - Files: `crates/claw-memory/src/semantic.rs`

- [x] 4. 创建端到端测试链

  **What to do**:
  - 创建 `tests/vector_chain.rs` 文件
  - 实现三个测试链：
    1. 向量生成测试链
    2. 语义搜索测试链
    3. 端到端记忆测试链
  - 测试模拟真实用户场景

  **Must NOT do**:
  - 不使用硬编码向量
  - 不使用 Mock 嵌入

  **Recommended Agent Profile**:
  - **Category**: `unspecified-high`
    - Reason: 需要设计全面的测试场景
  - **Skills**: []

  **Parallelization**:
  - **Can Run In Parallel**: NO
  - **Parallel Group**: Wave 2 (依赖 Task 3)
  - **Blocks**: F1
  - **Blocked By**: Tasks 1, 2, 3

  **References**:
  - `tests/e2e.rs` - 现有测试结构
  - Tasks 2, 3 的实现 - 新的嵌入和搜索系统

  **Acceptance Criteria**:
  - [ ] 创建 `tests/vector_chain.rs`
  - [ ] 三个测试链都通过
  - [ ] 测试使用真实嵌入（非 Mock）

  **QA Scenarios**:

  ```
  Scenario: 测试链验证
    Tool: Bash
    Preconditions: fastembed 模型已下载
    Steps:
      1. 运行 `cargo test --test vector_chain`
      2. 验证所有三个测试链通过
      3. 验证测试输出显示真实的向量操作
    Expected Result: 所有测试通过
    Evidence: .sisyphus/evidence/task-4-test-chain.txt
  ```

  **Commit**: YES
  - Message: `test(memory): add end-to-end vector test chain`
  - Files: `tests/vector_chain.rs`

---

## Final Verification Wave

- [x] F1. **编译和测试验证** — `quick`
  运行 `cargo build` 和 `cargo test`，验证所有代码编译通过且测试成功。
  Output: `Build [PASS/FAIL] | Tests [N pass/N fail] | VERDICT`

---

## Commit Strategy

- **1**: `feat(memory): add fastembed dependency` - Cargo.toml
- **2**: `feat(memory): integrate fastembed for vector embeddings` - vector.rs
- **3**: `feat(memory): update semantic search with fastembed` - semantic.rs
- **4**: `test(memory): add end-to-end vector test chain` - tests/vector_chain.rs

---

## Success Criteria

### Verification Commands
```bash
cargo build  # Expected: 成功编译
cargo test   # Expected: 所有测试通过
```

### Final Checklist
- [ ] fastembed 依赖已添加
- [ ] 向量嵌入使用真实模型
- [ ] 语义搜索使用新嵌入
- [ ] 端到端测试链创建
- [ ] 所有测试通过
