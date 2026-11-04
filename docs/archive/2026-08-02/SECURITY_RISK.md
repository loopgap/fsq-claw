# SECURITY RISK

**Date:** 2026-06-14

## Current Security Architecture

### PolicyGate (claw-tools/src/registry.rs)
- **Mode:** Risk-based (WhitelistAuto / ManualConfirm / ReadOnly)
- **Per-tool routing:** ToolPolicyHint enum (Command, File, Fetch, SearchPath, Default)
- **Command blocking:** blocked_commands list from config
- **Path blocking:** blocked_paths + allowed_paths from config
- **Domain filtering:** allowed_domains + private host detection (IPv4/IPv6)
- **Execution timeout:** Per-tool via ToolLimits, enforced by tokio::time::timeout
- **Output truncation:** max_output_bytes enforced

### What's Good ✅
1. All tool dispatch goes through ExecutionKernel → ToolRegistry → PolicyGate
2. No direct `Tool::execute()` calls in runtime path
3. Command blocking works (rm -rf / blocked)
4. Private host detection works (127.x, 10.x, 192.168.x, fc00::/7, fe80::/10)
5. Timeout enforcement on tool execution
6. Output size limits

### What's Missing 🔴

| Gap | Severity | Description |
|---|---|---|
| No capability model | HIGH | Current is risk-level, not capability-based. Need tool:read_file, tool:shell, device:write etc. |
| Sandbox is fake | CRITICAL | No WASM, just shell executor. fuel_limit/memory_limit dead code. |
| No audit on deny | HIGH | PolicyGate returns Deny but doesn't emit audit event |
| Shell registered in EmbeddedAgent | HIGH | Embedded profile includes ShellTool — should be deny-by-default |
| No path traversal protection | MEDIUM | `normalize_path()` resolves ~/ but doesn't check for ../  traversal |
| No secret redaction in logs | MEDIUM | tracing logs could leak API keys or tokens |
| BashTool has no output limit | MEDIUM | Only ToolLimits from PolicyGate, no tool-level default |
| Fetch domain whitelist empty by default | MEDIUM | If allowed_domains is empty, all domains pass |
| No Gateway authentication | N/A | No gateway crate exists yet |
| No device write policy | N/A | No device bridge exists yet |

### Tool Default Risk Classification

| Tool | Default Risk | Default Confirmation | Notes |
|---|---|---|---|
| bash | High | ✅ requires_confirmation=true | Has ShellTool safety check |
| shell | Medium | ❌ requires_confirmation=false | AST-level dangerous command detection |
| file | Low (read) / High (write) | ❌ | Risk depends on action arg |
| grep | Low | ❌ | Search only |
| glob | Low | ❌ | Search only |
| fetch | Medium | ❌ | Domain filtering active |
| mcp | Medium | ❌ | MCP tool proxy |

### Danger Pattern Scan

| Pattern | Found in Runtime Path | Count |
|---|---|---|
| `unimplemented!()` | ❌ No | 0 (only in test) |
| `todo!()` | ❌ No | 0 (only in test) |
| `panic!()` | ❌ No | 0 |
| `unwrap()` | ⚠️ Yes | ~5 in credentials.rs, ~3 in normalize_path fallbacks |
| `dbg!()` | ❌ No | 0 |
| `println!()` | ❌ No in lib | 0 |
| `unbounded_channel` | ❌ No | 0 |
| `std::thread::sleep` in async | ❌ No | 0 |

## Recommended Security Model (Phase 3)

```
Capability = {
    tool:read_file
    tool:write_file
    tool:grep
    tool:glob
    tool:fetch
    tool:shell:readonly
    tool:shell:dangerous
    memory:read
    memory:write
    device:read
    device:write
    gateway:admin
    provider:remote
    provider:local
}
```

Each Channel binds a capability set:
- CLI dev profile → high (explicit)
- Gateway → low (default)
- Telegram/Discord → no file write, no shell, no device write
- Embedded → no shell, no network, device:read only
