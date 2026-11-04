# Claw Kernel System — 剩余功能完成计划

## TL;DR

> **Quick Summary**: 完成 claw-kernel-system 原始计划中剩余的 17 个功能
>
> **Deliverables**:
> - 高级记忆系统（语义搜索、MEMORY.md、每日记忆、记忆浏览器）
> - 智能代理功能（梦境系统、SOP引擎、心跳检查、人类延迟模拟）
> - 系统健壮性（故障转移、错误恢复、MCP集成）
> - 用户界面（多面板布局、会话管理、工具调用可视化）
> - 工程化（性能优化、打包发布、基准测试）
>
> **Estimated Effort**: X-Large（17 个任务）
> **Parallel Execution**: YES - 5 waves

---

## Execution Strategy

```
Wave 1 (立即开始 - 核心功能):
├── Task 1: 语义搜索 (混合检索) [deep]
├── Task 2: 故障转移机制 [deep]
├── Task 3: 会话管理 [unspecified-high]
└── Task 4: 性能优化 [deep]

Wave 2 (Wave 1 后 - 记忆系统):
├── Task 5: MEMORY.md 管理 [unspecified-high]
├── Task 6: 每日记忆管理 [unspecified-high]
├── Task 7: 错误恢复机制 [deep]
└── Task 8: 心跳检查 [unspecified-high]

Wave 3 (Wave 2 后 - 高级功能):
├── Task 9: 梦境系统 [deep]
├── Task 10: SOP 引擎 [deep]
├── Task 11: MCP 服务器集成 [unspecified-high]
└── Task 12: 人类延迟模拟 [unspecified-high]

Wave 4 (Wave 3 后 - 界面):
├── Task 13: 多面板布局 [visual-engineering]
├── Task 14: 工具调用可视化 [visual-engineering]
├── Task 15: 记忆浏览器 [visual-engineering]
├── Task 16: 打包发布 [quick]
└── Task 17: 基准测试 [unspecified-high]
```

---

## TODOs

---

### Wave 1: 核心功能

---

- [x] 1. 语义搜索 (混合检索)

  **What to do**:
  - 实现混合检索：70% 向量 + 30% 全文
  - 添加 TF-IDF 全文搜索
  - 实现搜索结果合并和排序
  - 添加搜索缓存

  **References**:
  - `crates/claw-memory/src/vector.rs` — VectorIndex
  - `crates/claw-memory/src/sqlite.rs` — SqliteMemory

  **Acceptance Criteria**:
  - [ ] 混合检索工作
  - [ ] 搜索结果按相关性排序
  - [ ] `cargo test -p claw-memory` 通过

---

- [x] 2. 故障转移机制

  **What to do**:
  - 实现 Provider fallback 链
  - 实现指数退避重试
  - 实现断路器（失败阈值、自动恢复）
  - 实现健康检查

  **References**:
  - `crates/claw-providers/src/*.rs` — Provider 实现
  - `crates/claw-runtime/src/agent.rs` — Agent

  **Acceptance Criteria**:
  - [ ] Provider 故障时自动切换
  - [ ] 重试机制工作
  - [ ] 断路器工作

---

- [x] 3. 会话管理

  **What to do**:
  - 实现会话创建/切换/保存/恢复
  - 实现会话持久化（SQLite）
  - 实现会话列表和搜索

  **References**:
  - `crates/claw-runtime/src/context.rs` — Context
  - `crates/claw-memory/src/sqlite.rs` — SqliteMemory

  **Acceptance Criteria**:
  - [ ] 会话 CRUD 操作
  - [ ] 会话持久化
  - [ ] `cargo test -p claw-runtime` 通过

---

- [x] 4. 性能优化

  **What to do**:
  - 集成 mimalloc
  - 配置 LTO (Link-Time Optimization)
  - 配置 codegen-units=1
  - 配置静态链接

  **References**:
  - `Cargo.toml` — workspace 配置
  - `src/main.rs` — 入口

  **Acceptance Criteria**:
  - [ ] `cargo build --release` 通过
  - [ ] 二进制大小优化

---

### Wave 2: 记忆系统

---

- [x] 5. MEMORY.md 管理

  **What to do**:
  - 实现 MEMORY.md 读取/写入
  - 实现 MEMORY.md 合并/压缩
  - 实现 MEMORY.md 备份

  **Acceptance Criteria**:
  - [ ] MEMORY.md CRUD 操作
  - [ ] 自动压缩

---

- [x] 6. 每日记忆管理

  **What to do**:
  - 实现 memory/YYYY-MM-DD.md 格式
  - 实现每日记忆创建/读取/索引
  - 实现过期记忆清理

  **Acceptance Criteria**:
  - [ ] 每日记忆文件管理
  - [ ] 自动清理

---

- [x] 7. 错误恢复机制

  **What to do**:
  - 实现错误分类
  - 实现错误恢复路径
  - 实现错误重试

  **Acceptance Criteria**:
  - [ ] 错误分类正确
  - [ ] 恢复路径工作

---

- [x] 8. 心跳检查

  **What to do**:
  - 实现心跳调度
  - 实现心跳执行
  - 实现心跳监控

  **Acceptance Criteria**:
  - [ ] 定期心跳检查
  - [ ] 健康状态报告

---

### Wave 3: 高级功能

---

- [x] 9. 梦境系统

  **What to do**:
  - 实现 Light 阶段（整理短期记忆）
  - 实现 REM 阶段（生成反思）
  - 实现 Deep 阶段（晋升持久事实）

  **Acceptance Criteria**:
  - [ ] 三阶段梦境工作
  - [ ] 记忆晋升正确

---

- [x] 10. SOP 引擎

  **What to do**:
  - 实现 SOP 定义（TOML 格式）
  - 实现 SOP 触发（Cron/Webhook/Event）
  - 实现 SOP 执行

  **Acceptance Criteria**:
  - [ ] SOP 定义解析
  - [ ] 自动触发执行

---

- [x] 11. MCP 服务器集成

  **What to do**:
  - 实现 MCP 客户端
  - 实现 MCP 工具调用
  - 实现 MCP 错误处理

  **Acceptance Criteria**:
  - [ ] MCP 连接工作
  - [ ] 工具调用正确

---

- [x] 12. 人类延迟模拟

  **What to do**:
  - 实现延迟配置
  - 实现延迟计算
  - 实现延迟执行

  **Acceptance Criteria**:
  - [ ] 自然延迟效果
  - [ ] 可配置

---

### Wave 4: 界面

---

- [x] 13. 多面板布局

  **What to do**:
  - 实现多面板布局
  - 实现面板切换
  - 实现面板调整

  **Acceptance Criteria**:
  - [ ] 多面板显示
  - [ ] 面板切换流畅

---

- [x] 14. 工具调用可视化

  **What to do**:
  - 实现工具调用显示
  - 实现工具调用历史
  - 实现工具调用搜索

  **Acceptance Criteria**:
  - [ ] 工具调用实时显示
  - [ ] 历史查询

---

- [x] 15. 记忆浏览器

  **What to do**:
  - 实现记忆列表显示
  - 实现记忆详情显示
  - 实现记忆搜索/过滤

  **Acceptance Criteria**:
  - [ ] 记忆浏览
  - [ ] 搜索过滤

---

- [x] 16. 打包发布

  **What to do**:
  - 配置 release profile
  - 创建打包脚本
  - 测试单二进制文件

  **Acceptance Criteria**:
  - [ ] `cargo build --release` 成功
  - [ ] 单二进制文件可运行

---

- [x] 17. 基准测试

  **What to do**:
  - 创建 benches/ 目录
  - 添加关键路径基准测试
  - 配置 criterion

  **Acceptance Criteria**:
  - [ ] `cargo bench` 通过
  - [ ] 性能基准数据
