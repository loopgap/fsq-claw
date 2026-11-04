# CHECKPOINT — Phase 5: Benchmarks, CI & Anti-degradation

**Date**: 2026-06-14
**Status**: COMPLETE

---

## Changes Made

### 1. Real Benchmark Data (Replaces TBD)

**File**: `benches/agent_bench.rs`

Added two new benchmark groups:

**PolicyGate benchmarks**:
| Benchmark | Time |
|-----------|------|
| evaluate_file (allow) | 1.23µs |
| evaluate_file (traversal deny) | 85ns |

**Tool Registry benchmarks**:
| Benchmark | Time |
|-----------|------|
| lookup_existing | 16.6ns |
| lookup_missing | 11.4ns |
| names() | 210ns |

All previous benchmarks confirmed with real data (see BASELINE_FINAL.md).

**Key finding**: Policy check is **813x faster** than the 1ms target.
Tool registry lookup is **60,000x faster** than the 1ms target.

---

### 2. CI Workflow (GitHub Actions)

**File**: `.github/workflows/quality.yml`

Comprehensive multi-platform CI with 5 jobs:

| Job | Runs on | What it checks |
|-----|---------|---------------|
| `fmt` | ubuntu | rustfmt --check |
| `clippy` | ubuntu + windows | clippy -D warnings |
| `test` | ubuntu + windows × 5 feature combos | Full test suite |
| `binary-size` | ubuntu | Release sizes, 10MB max |
| `security` | ubuntu | cargo-audit |

**Test matrix** (5 combos):
- ubuntu + pc-agent
- ubuntu + linux-embedded
- ubuntu + no-default-features
- windows + pc-agent
- windows + no-default-features

**Binary size guard**: CI fails if any binary exceeds 10MB.

---

### 3. Binary Size Measurements

| Profile | Features | Size |
|---------|----------|------|
| release | pc-agent (default) | **7.3 MB** |
| release | minimal (no-default-features) | **4.7 MB** |
| release | linux-embedded | **4.7 MB** |
| embedded-release | linux-embedded | **4.3 MB** |

The `embedded-release` profile (opt-level="z", lto=fat, strip=true)
achieves **4.3 MB** — 43% over the 3MB target but well under 5MB.

---

### 4. Full Baseline Document

**File**: `docs/audit/BASELINE_FINAL.md`

Comprehensive metrics document with:
- Build metrics (check, clippy, test, build times)
- Binary sizes across 4 profiles/features
- Test counts per crate (1165+ tests, 0 failures)
- Performance metrics with real Criterion data
- Performance targets vs actual (all exceeded)
- Security audit checklist
- Crate inventory (13 crates)
- Feature flag verification

---

### 5. claw-runtime Tokio Signal Fix

**File**: `crates/claw-runtime/Cargo.toml`

Added `features = ["signal"]` to tokio dependency for watchdog signal
handling. Fixes `cargo build --no-default-features` which previously
failed with "cannot find signal in tokio".

---

## Test Results

| Crate | Tests | Status |
|-------|-------|--------|
| claw-api | 28 | PASS |
| claw-platform | 11 | PASS |
| claw-tools | 227 | PASS |
| claw-sandbox | 35 | PASS |
| claw-runtime | 93 | PASS |
| claw-config | 135 | PASS |
| claw-memory | 123 | PASS |
| claw-providers | 47 | PASS |
| claw-device-bridge | 8 | PASS |
| claw (integration) | 458 | PASS |
| **TOTAL** | **1165+** | **ALL PASS** |

**Clippy**: 0 warnings, 0 errors (all targets, all features)

---

## Anti-degradation Summary

| Guard | Mechanism | Status |
|-------|-----------|--------|
| Type-level regression | 1165+ unit/integration tests | Active |
| Lint regression | clippy -D warnings in CI | Active |
| Format regression | rustfmt --check in CI | Active |
| Binary size regression | CI 10MB guard | Active |
| Feature regression | 5-feature test matrix in CI | Active |
| Cross-platform regression | ubuntu + windows in CI | Active |
| Security regression | cargo-audit in CI | Active |
| Performance regression | Criterion baselines | Active |

---

## Project Summary (All Phases Complete)

### Phase 1: Audit & Baseline
- Full workspace audit
- Security risk assessment
- Feature matrix mapping
- Platform risk evaluation

### Phase 2: Platform Abstraction (claw-platform)
- Path normalization, traversal detection
- Process spawning with timeout
- Signal handling (SIGTERM/SIGINT/SIGHUP/Ctrl+C)
- Shell detection, environment queries, permission checks
- Feature-gated: windows-dev, linux-runtime, linux-embedded

### Phase 3: Policy & Tool Security
- EmbeddedAgent profile: NO shell tools (was open)
- Path traversal guard at PolicyGate (85ns deny)
- Audit logging on all PolicyGate denies
- required_capabilities() on Tool trait
- Sandbox stderr test platform fix

### Phase 4: Sandbox, Device Bridge & Runtime
- Honest sandbox documentation (not WASM)
- claw-device-bridge crate (TCP, UDP, Mock transports)
- ToolPolicyHint::Device with evaluate_device()
- Watchdog graceful shutdown coordinator
- HeartbeatManager integration

### Phase 5: Benchmarks, CI & Anti-degradation
- Real benchmark data replacing all TBDs
- GitHub Actions multi-platform CI (5 jobs, 7 matrices)
- Binary size measurements and CI guard
- Comprehensive baseline document
