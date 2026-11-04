# Claw GUI

`claw-gui` 是 Claw Kernel 的 Tauri 2 + React 桌面界面。运行时行为、错误、
确认、恢复和状态投影由 `RuntimeFacade` 持有；前端只消费 canonical
`runtime-event` 与 snapshot，不维护第二套运行时事实。

当前架构与已知限制以仓库级文档为准：

- [运行时架构](../../docs/CLAW_RUNTIME_ARCHITECTURE.md)
- [开发与验证](../../docs/DEV.md)
- [当前状态](../../docs/STATUS.md)
- [协作规范](../../AGENTS.md)

## 开发

在本目录运行：

```powershell
npm ci --ignore-scripts
npm run typecheck
npm run lint
npm test -- --run
npm run build
```

`npm run dev` 只用于浏览器视觉预览；原生桌面流程使用 `npm run tauri:dev`，
由项目锁定的 `@tauri-apps/cli` 启动，不依赖全局 `cargo-tauri`。
发布或交付前仍必须回到仓库根目录执行 `scripts/quality-check.ps1`，并以同一
HEAD 的质量证据为准。
