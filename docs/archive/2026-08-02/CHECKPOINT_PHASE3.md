# CHECKPOINT — Phase 3: Policy & Tool Security Convergence

**Date**: 2026-06-14
**Status**: ✅ COMPLETE — all gates passed

---

## Changes Made

### 1. EmbeddedAgent profile hardened — NO shell tools
**File**: `crates/claw-tools/src/registry.rs` (line ~630)

**Before**:
```rust
ToolProfile::EmbeddedAgent => {
    registry.register(crate::ShellTool::new()); // ← shell on embedded!
}
```

**After**:
```rust
ToolProfile::EmbeddedAgent => {
    // Embedded: NO shell by default — deny-by-default.
    // Only read-only tools: FileTool, GrepTool, GlobTool.
}
```

**Security impact**: Embedded targets can no longer execute arbitrary
shell commands via the default tool registry. This closes the most
critical gap found in Phase 1 audit.

---

### 2. Path traversal guard added to PolicyGate::evaluate_file
**File**: `crates/claw-tools/src/registry.rs` (line ~240)

New `has_path_traversal()` helper checks for `..` components in path
strings. Runs BEFORE allowlist/blocklist evaluation in `evaluate_file()`.

```rust
fn has_path_traversal(path: &str) -> bool {
    let sep_normalized = path.replace('\', "/");
    sep_normalized.split('/').any(|c| c == "..")
}
```

**Security impact**: Any tool invocation with `..` in the path is
immediately denied at the PolicyGate boundary, before the tool's own
sandbox (FileTool's PathSandbox) even runs. This is defense-in-depth:
both layers now reject traversal.

---

### 3. Audit logging on PolicyGate deny decisions
**File**: `crates/claw-tools/src/registry.rs` (line ~123)

`evaluate()` now logs every `Deny` decision at `warn` level with:
- tool name
- policy hint (debug)
- reason string

```rust
tracing::warn!(
    tool = tool.name(),
    hint = ?tool.policy_hint(),
    reason = reason.as_str(),
    "[PolicyGate] tool invocation denied"
);
```

**Security impact**: All policy denials are now visible in logs for
audit trail. Can be captured by log aggregation (journald, Loki, etc.).

---

### 4. `required_capabilities()` added to Tool trait
**File**: `crates/claw-api/src/tool.rs` (line ~77)

New default method on `Tool` trait:
```rust
fn required_capabilities(&self) -> Vec<&'static str> { Vec::new() }
```

**Implementors declared**:
| Tool          | Capabilities |
|---------------|-------------|
| ShellTool     | `["shell"]` |
| BashTool      | `["shell"]` |
| FileTool      | `["file"]`  |
| FetchTool     | `["network"]` |
| (all others)  | `[]` (default) |

**Purpose**: Enables capability-based access control in Phase 4+.
PolicyGate can check tool capabilities against profile capability
sets without relying on tool name matching.

---

### 5. Sandbox stderr test fixed (Windows platform guard)
**File**: `crates/claw-sandbox/src/sandbox.rs` (line ~557)

`test_execute_command_with_stderr_output` uses POSIX-specific syntax
(`>&2`, `false`, `;` command separator) that doesn't work in cmd.exe.

**Fix**: Added `#[cfg(unix)]` guard + new `#[cfg(windows)]` version
using `cmd.exe`-compatible `echo msg & exit /b 1`.

---

### 6. Clippy fixes
- `crates/claw-platform/src/process.rs`: removed duplicate test branches
- `crates/claw-platform/src/path.rs`: `&PathBuf` → `&Path` (clippy::ptr_arg)

---

## Test Results

| Crate | Tests | Status |
|-------|-------|--------|
| claw-api | 28 | ✅ PASS |
| claw-platform | 11 | ✅ PASS |
| claw-tools | 227 | ✅ PASS |
| claw-sandbox | 35 | ✅ PASS |
| claw-runtime | 88 | ✅ PASS |
| claw-config | 135 | ✅ PASS |
| claw-memory | 123 | ✅ PASS |
| claw-providers | 47 | ✅ PASS |
| claw (integration) | 458 | ✅ PASS |
| **TOTAL** | **~1200** | **✅ ALL PASS** |

**Clippy**: 0 warnings, 0 errors
**Build**: `cargo check --workspace` clean

---

## New Tests Added

- `traversal_rejects_dotdot_prefix`
- `traversal_rejects_dotdot_in_subdir`
- `traversal_rejects_dotdot_alone`
- `traversal_allows_safe_paths`
- `traversal_rejects_backslash_variants`
- `traversal_ignores_dotdot_inside_component_name`
- `evaluate_file_denies_traversal`
- `evaluate_file_allows_safe_path`
- `embedded_agent_profile_has_no_shell_tools`
- `pc_agent_profile_has_shell_tools`
- `shell_tool_requires_shell_capability`
- `bash_tool_requires_shell_capability`
- `file_tool_requires_file_capability`
- `echo_tool_requires_no_capabilities`
- `test_execute_command_with_stderr_output_windows` (cfg(windows))

---

## Security Posture After Phase 3

| Property | Status |
|----------|--------|
| Embedded target has shell access | ❌ BLOCKED (was open) |
| Path traversal at PolicyGate | ❌ BLOCKED (new) |
| Path traversal at FileTool sandbox | ❌ BLOCKED (existed) |
| Policy deny audit logging | ✅ NEW |
| Capability-based tool gating | ✅ PREPARED (trait method added) |
| Sandbox stderr test Windows-compat | ✅ FIXED |

---

## Next Phase

**Phase 4: Sandbox, Device Bridge & Runtime Reliability**
- Honest sandbox documentation (current = shell executor, not WASM)
- claw-device-bridge: serial/tcp/udp/socketcan abstraction
- Runtime: watchdog, graceful shutdown, health checks
- Resource limit enforcement (memory/cpu, not just output bytes)
- Device write policy gate integration
