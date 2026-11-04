# Dirty Cleanup Continuation — 2026-08-03

这是在原始 `CLEANUP_MANIFEST.md` 和 `cleanup-inventory.csv` 之后追加的当前批次记录。原始历史内容保持不变；当前工作区清单见同目录的 `cleanup-inventory-current-2026-08-03.csv`。

## 当前基线

- 清理前 HEAD：`61af9a329284aadd9bf2e62051870808f1f23c7c`。
- 本批次形成三个本地、未推送提交：
  - `8ed546c`：治理与 UI 质量门禁。
  - `429413c`：Runtime/API Projection、intelligence、capability 和 durable facade。
  - `572f3ba`：Tauri/React canonical runtime event、Run Center、品牌、多语言和自适应 UI。
- Cargo.lock SHA-256：`1be11299df98c7ff1ca5c9b9923b84c0aa6313ea8a4eefae848b78c2706af4ea`。
- `crates/claw-gui/package-lock.json` SHA-256：`e279c5eec36c2ce93379cd5daba520cee4526cc9b12a53c605dffdb5223303c7`。

## 处置

- 50 个 tracked dirty 功能/治理/文档文件已按 governance、runtime、gui、evidence 四批次纳入本地提交。
- 7 个未跟踪生产文件经引用检查后纳入 Runtime/GUI 提交，没有删除。
- `target/`、`node_modules/`、`dist/`、`.tmp/`、`.sisyphus/evidence/` 和 `.codegraph/daemon.pid` 继续按精确 ignore 规则处理，不进入提交。
- memory、checkpoint、backup、audit、recovery 和 CodeGraph 状态未删除、未覆盖。
- 没有发现可在本批次安全 RETIRE 的 tracked 源码或配置。

## 保留的明确边界

- Worktree stage/commit 仍为 `Unavailable`/fail-closed，直到 RuntimeFacade capability、确认、audit 和 preimage 完整接通。
- TUI legacy builder 仅保留兼容/测试用途；生产调用关系未确认前不删除。
- 旧 `stream_message` 和 legacy chat commands 只作为兼容适配器；新 GUI 使用 `start_run` + `runtime-event`。

## 最小验证

- Runtime：`cargo fmt --all -- --check`、Runtime/API check、clippy、Runtime 全目标测试通过。
- GUI：Tauri Rust check/test、`npm run typecheck`、`npm run lint`、`npm test -- --run`、`npm run build` 通过。
- UI scorecard：100/100。
- 每个批次提交前执行 staged diff check。

## 当前状态

本 continuation 记录的是本地收口结果，不代表发布验证。后续仍需在最终 HEAD 上执行完整严格质量门禁；如果工作树或清单继续变化，必须重新生成证据。任何未通过的 required stage 都必须保持 `UNVERIFIED`。
