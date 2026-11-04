# PLATFORM RISK

**Date:** 2026-06-14

## Supported Targets

| Target | Tier | Status |
|---|---|---|
| `x86_64-pc-windows-msvc` | Dev host | ✅ cargo check/test pass (1 test fail) |
| `x86_64-unknown-linux-gnu` | Behavior truth | ❓ Not tested in this audit |
| `aarch64-unknown-linux-gnu` | Deploy target | ❓ Not tested in this audit |

## Platform-Specific Code Locations

### `#[cfg(windows)]` / `#[cfg(not(windows))]`
- `crates/claw-sandbox/src/sandbox.rs` — script extension (.bat vs .sh), command runner (cmd vs sh)
- No other crate has platform-specific compilation

### `#[cfg(feature = "embedded")]`
- `src/main.rs` — tokio worker threads, SQLite pool size, config defaults
- `crates/claw-tools/src/lib.rs` — feature gate marker
- `crates/claw-config/src/lib.rs` — feature gate marker

## Risks

1. **No `claw-platform` abstraction** — platform differences are inlined in business code
2. **Sandbox behavior differs** — Windows cmd vs Linux sh produce different test results
3. **No ARM64 cross-compilation setup** — no cross toolchain, no QEMU config
4. **Path handling** — `normalize_path()` in registry.rs uses `dirs::home_dir()` which works cross-platform but no Windows UNC path handling
5. **Shell tool** — `Command::new("sh")` in BashTool will fail on Windows without WSL
6. **Signal handling** — No signal abstraction (SIGTERM, SIGINT) for graceful shutdown
7. **File permissions** — No Unix permission checking in file tool

## Action Required (Phase 2)

- Create `claw-platform` crate with path/signal/process/clock/permission abstractions
- Move all `#[cfg(target_os)]` into claw-platform
- Business crates use claw-platform API only
