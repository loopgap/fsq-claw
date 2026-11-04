# BASELINE INITIAL

**Date:** 2026-06-14
**Platform:** Windows x86_64 (x86_64-pc-windows-msvc)
**Rust Edition:** 2024

## Build Metrics

| Command | Result | Time |
|---|---|---|
| `cargo check --workspace` | ✅ PASS | 4.36s |
| `cargo clippy --workspace --all-targets -- -D warnings` | ✅ PASS (0 warnings) | 0.85s |
| `cargo test --workspace` | ⚠️ PASS (1 failure) | ~10s |
| `cargo build --release` (default) | ✅ PASS | ~60s |
| `cargo build --release --no-default-features` | ✅ PASS | ~47s |

## Binary Size

| Profile | Features | Size | vs Target |
|---|---|---|---|
| release | default (pc-agent) | **7.3 MB** | ❌ >5MB |
| release | no-default-features (minimal) | **4.7 MB** | ✅ <5MB |
| embedded-release | (not tested) | TBD | Target: <3MB |

## Test Counts

| Category | Passed | Failed | Ignored |
|---|---|---|---|
| Unit tests (all crates) | ~487 | 1 | 3 |
| Integration tests | 26 | 0 | 3 |
| E2E tests | 123 | 0 | 0 |
| Anti-regression | 135 | 0 | 0 |
| Protocol compliance | 210 | 0 | 0 |
| **Total** | **~981** | **1** | **3** |

## Performance Metrics (TBD — Phase 8)

| Metric | Target | Windows x86_64 | Linux x86_64 | ARM64 |
|---|---|---|---|---|
| Cold start | <10ms | TBD | TBD | TBD |
| Config load | <5ms | TBD | TBD | TBD |
| Policy check | <1ms | TBD | TBD | TBD |
| Tool registry lookup | <1ms | TBD | TBD | TBD |
| Memory search | <50ms | TBD | TBD | TBD |
| Sandbox startup | <100ms | TBD | TBD | TBD |
| Binary size (minimal) | <5MB | **4.7 MB** ✅ | TBD | TBD |
| Binary size (full) | <10MB | **7.3 MB** | TBD | TBD |

## Known Failure

`sandbox::tests::test_execute_command_with_stderr_output`
- Windows: `echo err_msg >&2; false` doesn't produce expected non-zero exit in cmd.exe
- Fix: Add `#[cfg(not(windows))]` or adjust Windows test script

## Git State

- Working tree: uncommitted changes present
- No CHECKPOINT.md or TASK_STATE.md exists yet
