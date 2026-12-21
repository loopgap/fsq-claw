# Seam 目录（初始建表，2026-12-22）

Schema 与流程的唯一规范源：`docs/specs/2026-12-21-0.0.1-beta-final-spec.md` §13.6（seam 表七列、契约门控替换五步、radar 纪律）。本表是初始盘点 + 候选扩充；`status=candidate` 的行只是登记，未实施、未批准。kernel 行永不进替换流程（§13.7 裁决）。首期 radar 基线见 `docs/frontier/radar/2026-12-22.md`。

## 现役 seam（按源码盘点）

| seam_id | component | layer | contract_binding | upstream | replacement_constraints | status / last_reviewed |
|---|---|---|---|---|---|---|
| durable-execution | `crates/claw-runtime`（graph/checkpoint/execution） | kernel | `runtime-contracts.json` durable/recovery 契约 + TLA+（`scripts/check-formal-models.py`） | self | AGENTS §4：durable-before-side-effect、原 run_id 恢复、Prepared/Uncertain 不自动重试 | 现役 / 2026-12-22 |
| safety-policy | `crates/claw-runtime`（policy/capability）+ `crates/claw-sandbox` | kernel | fail-closed 注册/执行契约 + TLA+ | self | 单 registry、执行入口再校验、profile 非安全边界 | 现役 / 2026-12-22 |
| recovery | `crates/claw-runtime`（recovery/reconcile） | kernel | recovery 契约族（execution-recovery 等） | self | 不确定副作用显式裁决、不伪造终态 | 现役 / 2026-12-22 |
| governance | `crates/claw-api/src/governance.rs`、`crates/claw-runtime/src/governance.rs` | kernel | governance-contract 门 + facade 审批链 | self | proposal→approve→apply、单事实源 | 现役 / 2026-12-22 |
| audit | `crates/claw-runtime`（audit/event ledger） | kernel | audit 契约（写失败显式失败） | self | append-only、写失败不静默降级 | 现役 / 2026-12-22 |
| behavior-contracts | `scripts/runtime-contracts.json`（36 契约/281 requiredTests）+ TLA+ 模型 | contract | 自身即契约面 | self | 替换必先扩契约证等价（§13.6 五步） | 现役 / 2026-12-22 |
| gui-platform | `crates/claw-gui`（GPUI 绑定） | upstream-reuse | gui-native-entrypoint/gui-release-build 门 + parity 走查 | gpui 0.3.0（Zed） | 本地 store 仅投影、facade 单入口 | 现役 / 2026-12-22 |
| provider-transport | `crates/claw-providers`（`openai.rs` 双协议 Chat Completions/Responses + 自研 SSE/retry） | adapter | provider-completion/provider-tool-media 契约 + Provider trait 安全钩子 | self → genai 0.7.1 试点 | 安全钩子（resource_identity/capabilities/supports_request_cancellation/supports_bounded_io/tool_names_for_request/chat_with_context）必自研，仅复用商品协议传输层；**2026-12-22 用户裁决＝genai 单 provider 试点后推广（spec §13.10 第 5 项），实施待 greenlight** | 现役 / 2026-12-22 |
| memory-store | `crates/claw-memory`（SQLite/FTS5） | adapter | storage-* 契约族 | sqlx 0.9 | 存储增长/恢复窗口契约、迁移可回滚 | 现役 / 2026-12-22 |
| microduck-extension | `crates/claw-microduck` + `integrations/microduck` | contract+adapter | microduck-* 契约族 + motion scope 绑定 | robotd 上游锚定 | Q1（B9）后 runtime 零扩展知识；motion 绑原 lease+fingerprint+budget | 现役 / 2026-12-22 |

## 候选 seam（2026-12-22 radar 首期扩充；全部未实施，实施须走 §13.6 五步 + 单项批准）

| seam_id | component（落点） | layer | 动机与约束 | upstream | status |
|---|---|---|---|---|---|
| mcp-tool-ingest | `crates/claw-api/src/mcp.rs`（已有）+ 工具注册链 | adapter | MCP 已入 AAIF（Linux Foundation）中立治理，工具接入面标准化；接入工具仍过单 registry fail-closed + capability 声明 | MCP spec（AAIF） | candidate |
| a2a-delegation | 新增代理委派 adapter（落点待设计） | adapter | A2A 1.0（Linux Foundation）代理间委派；委派不得绕过 durable checkpoint/audit，远端代理视为不可信输入 | A2A spec（LF） | candidate |
| acp-gui-agent | `crates/claw-gui` 代理插入面 | adapter | ACP（Zed）把 agent 服务端与编辑器 UI 解耦；GUI 仍只做后端事件投影，ACP 会话必须经 facade | agentclientprotocol.com | candidate |
| code-mode-orchestration | 代码编排执行面（落点待设计） | adapter | Code Mode（Cloudflare/Anthropic/Claude Code 实验特性）：模型写代码批量调工具，token 大幅下降；**必须置于 sandbox/safety kernel 之后**，生成代码与直接工具调用同权限同审计 | Claude Code / FastMCP 等实现参考 | candidate |
| skills-distribution | `skills/`（SKILL.md 已对齐 Agent Skills 格式） | upstream-reuse | Agent Skills 已捐 AAIF（2026-10-22），分发格式中立化；加载/策略仍归本仓 harness（标准只定格式不定执行） | agentskills.io（AAIF） | candidate |
| provider-transport-reuse | 同 provider-transport | adapter→upstream-reuse 候选 | 见现役行；**暂不登记结论** | genai 0.7.1 / async-openai / aither 0.27 / rig（pre-1.0） | pending-decision |