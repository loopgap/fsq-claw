# Claw GUI

`claw-gui` 是 Claw Kernel 的原生 GPUI 桌面界面。运行时行为、错误、
确认、恢复和状态投影由 `RuntimeFacade` 持有；前端只消费 canonical
runtime-event 与 snapshot，不维护第二套运行时事实。

当前架构与已知限制以仓库级文档为准：

- [运行时架构](../../docs/CLAW_RUNTIME_ARCHITECTURE.md)
- [开发与验证](../../docs/DEV.md)
- [当前状态](../../docs/STATUS.md)
- [协作规范](../../AGENTS.md)

## 启动与运行时行为

- **无控制台**：Windows release 构建链接为 GUI 子系统（PE Subsystem 2），
  启动时不附带常驻黑窗；debug 构建保留 stderr 便于诊断。
- **单实例**：二次启动会请求既有窗口聚焦并自行退出，不装配第二个
  runtime。主实例崩溃或被强杀后，OS 自动释放回环端口，下次启动正常
  接管并作为唯一实例打开。
- **启动错误落盘**：release 下无控制台，致命启动失败会写入配置根
  `logs/startup-error.log`（追加、带时间戳与错误链）；写失败时保留
  原 stderr/退出码语义。
- **配置根**：release 以进程当前目录为配置根；临时真机验收请使用独立
  临时目录，避免污染真实配置与诊断日志。

## 打包模板

三平台桌面壳模板位于 `crates/claw-gui/packaging/`：

- `macos/`：`Info.plist`（bundle 标识、可执行名、图标、高分辨率声明）与
  配套 `claw-gpui.icns`（由 `generate_icns.py` 以 `src/native/icons/128x128.png`
  经纯标准库生成，`icp7` PNG 块）；激活策略 `ActivationPolicy::Regular` 与
  Dock reopen 回调在原生代码内。
- `linux/`：`.desktop` 入口（`Terminal=false`、图标、WMClass）与 hicolor
  图标。
- `windows/`：子系统与图标嵌入说明；release PE 子系统在构建主机用
  `dumpbin /headers` 或 `scripts/gui-acceptance-preflight.py` 核验。

签名、公证、dmg/MSI/NSIS 安装包与供应链材料不在当前 beta 边界内。

## 开发

在仓库根目录运行原生界面：

```text
cargo run --locked -p claw-gui --no-default-features --features native --bin claw-gpui
```

对应测试与静态检查：

```text
cargo test --locked -p claw-gui --no-default-features --features native --bin claw-gpui
cargo clippy --locked -p claw-gui --all-targets -- -D warnings
cargo fmt --all -- --check
```

需要图形设备的窗口回归用例被标记为 ignored，在 Windows 桌面环境运行：

```text
cargo test --locked -p claw-gui --no-default-features --features native --bin claw-gpui -- --ignored --nocapture
```

发布或交付前仍必须回到仓库根目录执行 `scripts/quality-check.py`，并以同一
HEAD 的质量证据为准。
