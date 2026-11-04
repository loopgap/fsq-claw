# Feature matrix

This matrix describes the Cargo capability boundary **as of 2026-08-02**. Historical
score reports do not override these manifests or the executable quality gates.
For the current boundary, read the root `Cargo.toml` `[features]` table and
`[workspace] members` directly; this file is retained as an audit snapshot and
must not be cited as a current capability statement.

## Root profiles

| Feature | Enabled capabilities | Deliberately absent |
|---|---|---|
| `pc-agent` (default) | cloud providers, network and shell tools, TUI, Telegram, channels, sandbox, keyring, device bridge, mimalloc | GUI (separate Tauri package) |
| `win-dev` | shell tools, channels, keyring, mimalloc | cloud providers, network tools, TUI, sandbox, device bridge |
| `linux-runtime` | cloud providers, network and shell tools, channels, sandbox, keyring, device bridge, mimalloc | TUI, Telegram |
| `linux-embedded` | embedded configuration defaults, device bridge | cloud providers, network and shell tools, TUI, channels, sandbox, keyring, mimalloc |
| `minimal` | embedded configuration defaults and the bounded file/search/memory/checkpoint baseline | device bridge and every optional host integration |

`embedded-release` is a Cargo build profile (`--profile embedded-release`), not
a feature. It changes code generation only; the caller must still select an
explicit capability profile such as `--features linux-embedded` or
`--features minimal`.

## Per-crate boundaries

| Crate | Default features | Optional implemented features |
|---|---|---|
| `claw-config` | `keyring` | `keyring`, `embedded` |
| `claw-runtime` | none | `robot` |
| `claw-tools` | none | `network`, `shell`, `robot`, `sandbox` |
| `claw-memory` | `sqlite` | `sqlite` |
| `claw-device-bridge` | none | none; TCP and UDP are always compiled |
| `claw-platform` | none | none |

Empty marker features and transport stubs are intentionally absent. A new
feature must select real code, have contract tests, and be included in the
appropriate dependency-boundary gate before it is advertised.
