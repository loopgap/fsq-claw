# 代码质量修复执行指南

## 快速开始

运行以下命令开始执行修复计划：

```bash
/start-work quality-fix
```

## 执行流程

### Wave 1: 并行执行（8个任务）

系统将同时启动以下任务：

1. **修复e2e.rs Mock生命周期** (紧急)
   - 文件：tests/e2e.rs
   - 修改：4个Mock实现的生命周期问题
   - 预计时间：5分钟

2. **格式化Rust代码**
   - 命令：`cargo fmt --all`
   - 预计时间：2分钟

3. **拆分dream.rs**
   - 文件：crates/claw-memory/src/dream.rs
   - 目标：拆分为4个模块
   - 预计时间：15分钟

4. **拆分app.rs**
   - 文件：crates/claw-tui/src/app.rs
   - 目标：拆分为4个模块
   - 预计时间：15分钟

5. **拆分agent.rs**
   - 文件：crates/claw-runtime/src/agent.rs
   - 目标：拆分为4个模块
   - 预计时间：15分钟

6. **补充文档覆盖率**
   - 目标：所有公共API添加文档
   - 预计时间：20分钟

7. **补充claw-telegram测试**
   - 文件：crates/claw-telegram/src/bot.rs
   - 预计时间：15分钟

8. **补充claw-channels测试**
   - 文件：crates/claw-channels/src/cli.rs
   - 预计时间：15分钟

### Wave 2: 依赖任务（2个任务）

9. **补充main.rs集成测试**
   - 依赖：Wave 1的测试任务完成
   - 预计时间：15分钟

10. **运行完整质量检查**
    - 依赖：所有任务完成
    - 命令：
      ```bash
      cargo clippy -- -D warnings
      cargo fmt -- --check
      cargo test
      cargo doc --no-deps
      ```
    - 预计时间：10分钟

## 验证标准

### 每个任务完成后验证：

1. **编译检查**
   ```bash
   cargo check --all-targets
   ```

2. **测试检查**
   ```bash
   cargo test
   ```

3. **Clippy检查**
   ```bash
   cargo clippy -- -D warnings
   ```

### 最终验证：

1. **代码格式**
   ```bash
   cargo fmt -- --check
   ```

2. **文档生成**
   ```bash
   cargo doc --no-deps
   ```

3. **质量报告**
   - Clippy警告数量：0
   - 测试覆盖率：>80%
   - 文档覆盖率：>90%

## 风险处理

### 如果任务失败：

1. **检查错误信息**
   - 查看具体的编译错误
   - 查看测试失败原因

2. **回滚操作**
   - 如果修改导致问题，回滚到修改前的状态
   - 使用git恢复：`git checkout -- <file>`

3. **重新执行**
   - 修复问题后重新执行任务
   - 确保所有测试通过

### 如果Wave 1失败：

1. **优先修复紧急任务**
   - 先修复e2e.rs Mock生命周期问题
   - 确保测试可以运行

2. **延迟非关键任务**
   - 如果大文件拆分失败，可以延迟到下一个版本
   - 优先保证测试通过

## 成功标准

### 最终目标：

1. ✅ 所有测试通过
2. ✅ 无Clippy警告
3. ✅ 代码格式规范
4. ✅ 文档覆盖率 > 90%
5. ✅ 测试覆盖率 > 80%

### 质量评分目标：

- **当前评分**: 90/100 (A)
- **目标评分**: 95/100 (A+)

## 执行后的操作

### 1. 提交代码

```bash
git add .
git commit -m "fix: 修复所有代码质量问题

- 修复e2e.rs Mock实现生命周期问题
- 格式化所有Rust代码文件
- 拆分大文件（dream.rs, app.rs, agent.rs）
- 补充文档覆盖率
- 补充测试覆盖率

质量评分：95/100 (A+)"
```

### 2. 生成质量报告

```bash
# 运行质量检查脚本
./scripts/quality_check.sh

# 或手动运行
cargo clippy -- -D warnings > .tmp/clippy_report.txt
cargo test > .tmp/test_report.txt
cargo doc --no-deps > .tmp/doc_report.txt
```

### 3. 更新文档

- 更新README.md中的质量徽章
- 更新CHANGELOG.md中的修复记录
- 更新docs/quality.md中的质量报告

## 注意事项

### 开发规范遵守：

1. **临时文件**
   - 所有临时文件放在.tmp/目录
   - 脚本放在scripts/目录
   - 项目文档放在docs/目录

2. **代码风格**
   - 遵循Rust官方风格指南
   - 使用cargo fmt格式化
   - 遵循Clippy建议

3. **测试规范**
   - 每个公共函数至少3个测试
   - 测试命名：test_{功能}_{场景}_{预期结果}
   - 使用测试数据工厂

4. **文档规范**
   - 所有公共API必须有文档
   - 文档包含示例代码
   - 文档包含错误说明

## 监控和调试

### 查看任务进度：

```bash
# 查看所有任务
task list

# 查看特定任务
task get <task-id>

# 查看任务日志
task logs <task-id>
```

### 调试失败任务：

```bash
# 查看任务输出
task output <task-id>

# 查看任务错误
task errors <task-id>

# 重新执行任务
task retry <task-id>
```

## 联系和支持

如果遇到问题：

1. **查看文档**
   - docs/DEV.md - 开发规范
   - docs/QUALITY.md - 质量标准
   - docs/TROUBLESHOOTING.md - 故障排除

2. **查看日志**
   - .tmp/logs/ - 执行日志
   - .tmp/reports/ - 质量报告

3. **回滚操作**
   - 使用git回滚到稳定版本
   - 联系团队成员协助修复
