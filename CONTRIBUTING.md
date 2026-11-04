# Contributing

所有人类和 AI 协作者都必须先读取根目录 `AGENTS.md`。

## 工作流

1. 检查 dirty 状态，保护已有改动。
2. 使用 CodeGraph 探查结构，明确共享根因和影响范围。
3. 将工作拆成不重叠的批次，声明允许修改和明确不修改的文件。
4. 优先复用现有契约，做最小、可回滚的修改。
5. 先增加会失败的回归测试，再实现行为。
6. 运行适用的质量门禁，并记录命令、退出码和证据路径。

## Git 管理

- 分支使用 `codex/<topic>`、`feature/<topic>` 或 `fix/<topic>`，一个分支只承载一个可回滚目标；不要在没有明确授权时改写历史、合并、推送或删除远端分支。
- 提交保持单一意图，使用 `<type>(<scope>): <imperative summary>` 形式，例如 `fix(gui): keep workspace recovery visible`。源码、测试、文档和锁文件可以在同一提交中共存，但必须服务于同一行为变更。
- 暂存前后都先按路径审阅：`git diff`、`git diff --cached`、`git status --short`；避免用 `git add -A` 把构建产物、运行时状态或本地配置带入提交。
- 提交前运行 `pwsh -NoProfile -File scripts/git-preflight.ps1`。它只读检查差异空白、已跟踪但被忽略的文件、危险本地文件名和过大的 staged 文件，不会修改 Git 状态。
- 收口或发布前运行 `pwsh -NoProfile -File scripts/quality-check.ps1 -Stage all -StrictGitState`；只有同一 HEAD、干净树和锁文件哈希一致时才能使用 `VERIFIED`。
- 误操作恢复优先使用 `git reflog`、新分支和补丁导出；禁止用 `git reset --hard`、`git checkout --` 或无确认的 `git clean` 覆盖协作者改动。

## 协作边界

- 同一文件同一时间只有一个写入者。
- 并行任务使用独立 worktree 或明确的文件所有权。
- 不使用 reset、checkout、clean 或广泛递归删除覆盖其他人的成果。
- 不自动 commit、push、merge、发布或修改第三方资源。
- 未跟踪源码必须有明确归属，不能通过忽略规则隐藏。

## 交付格式

```text
目标：
范围内文件：
明确不修改：
当前基线与 dirty 状态：
假设：
验证命令与结果：
证据位置：
风险与未解决项：
下一步：
```
