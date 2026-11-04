# WORKSPACE AUDIT

**Date:** 2026-06-14
**Phase:** 1 — Fact Audit & Baseline Freeze
**Platform:** Windows x86_64 (dev-host)
**Status:** cargo check ✅ | cargo test ⚠️ (1 failure) | clippy ✅

---

## 1. Workspace Crates (10 + 1 root binary)

| Crate | Path | Role | Symbols | Status |
|---|---|---|---|---|
| `claw` (bin) | `src/main.rs` | CLI entry point, TUI launcher | 81 | ✅ Real |
| `claw-api` | `crates/claw-api/` | Core traits + types | 274 | ✅ Real |
| `claw-config` | `crates/claw-config/` | TOML config, credentials | 114 | ✅ Real |
| `claw-runtime` | `crates/claw-runtime/` | ExecutionKernel, TaskPool, Heartbeat | 414 | ✅ Real |
| `claw-providers` | `crates/claw-providers/` | Anthropic, OpenAI, Ollama | 310 | ✅ Real |
| `claw-tools` | `crates/claw-tools/` | Tool impl + PolicyGate + Registry | 490 | ✅ Real |
| `claw-sandbox` | `crates/claw-sandbox/` | **SHELL sandbox, NOT WASM** | 56 | ⚠️ FAKE |
| `claw-memory` | `crates/claw-memory/` | SQLite memory + dream system | 320 | ✅ Real |
| `claw-channels` | `crates/claw-channels/` | Channel abstraction | 19 | ⚠️ Thin |
| `claw-telegram` | `crates/claw-telegram/` | Telegram bot | 23 | ✅ Real |
| `claw-tui` | `crates/claw-tui/` | ratatui TUI | 860+ | ✅ Real |

**Total:** 129 files, 4442 symbols, 12382 edges

---

## 2. Core Trait Inventory

### 2.1 Provider Trait (`claw-api/src/provider.rs:9`)
- `name()`, `is_available()`, `chat()`, `stream_chat()`, `warmup()`, `models()`
- **Implementors:** AnthropicProvider, OpenAIProvider, OllamaProvider, MockProvider
- **Missing:** timeout, cancellation, rate limit, ProviderCapabilities, offline mode

### 2.2 Tool Trait (`claw-api/src/tool.rs:26`)
- `name()`, `description()`, `parameters()`, `execute()`, `requires_confirmation()`, `classify()`, `limits()`, `category()`, `policy_hint()`, `action_kind()`
- **Implementors:** BashTool, FileTool, GrepTool, GlobTool, FetchTool, ShellTool, McpTool, SkillTool
- **Good:** policy_hint + classify + limits already exist
- **Missing:** required_capabilities, sandbox_profile as first-class fields

### 2.3 Memory Trait (`claw-api/src/memory.rs:34`)
- `store()`, `search()`, `get()`, `delete()`, `update()`, `count()`, `clear()`
- **Implementors:** SqliteMemory, MockMemory
- **Missing:** namespace, trust level, TTL, compaction policy, poisoning protection

---

## 3. CRITICAL: Sandbox is Fake

README claims "WASM 沙箱隔离". **This is false.**

`Sandbox::execute()` = writes code to temp `.sh` file, runs `sh <script>` via `tokio::process::Command`.
- `fuel_limit` and `memory_limit` config fields exist but are **NEVER ENFORCED**
- Dependencies: only `tokio` + `tempfile`. No wasmtime.
- **Risk: HIGH** — creates false sense of security

---

## 4. Build Baseline (Windows x86_64)

| Metric | Value |
|---|---|
| `cargo check --workspace` | ✅ PASS (4.36s) |
| `cargo clippy` | ✅ PASS (0 warnings) |
| `cargo test --workspace` | ⚠️ 1 FAILURE |
| Release binary (default) | **7.3 MB** |
| Release binary (minimal) | **4.7 MB** |
| Target | x86_64-pc-windows-msvc |

---

## 5. Test Results: 1 Failure

`sandbox::tests::test_execute_command_with_stderr_output`
- Windows `cmd` vs `sh` stderr behavior difference
- Not a code bug, platform test gap

---

## 6. Stop-the-Line Findings

### 🔴 CRITICAL
1. Sandbox is fake — no WASM, shell executor only
2. README metrics ALL TBD

### 🟡 HIGH
3. No `claw-platform` crate
4. No standalone `claw-policy` crate
5. No embedded protocol or device bridge
6. Shell tool registered in EmbeddedAgent profile

### 🟢 MEDIUM
7. Feature matrix minimal
8. CI only Linux
9. claw-channels near-empty
