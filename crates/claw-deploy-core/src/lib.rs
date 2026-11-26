//! 部署包组装与校验的纯 Rust 事实源。
//!
//! 下沉自 `scripts/deploy/deploy-bundle.sh`（脚本本阶段保持不动，两实现并行
//! 对拍；对拍通过后脚本才允许瘦身指向本库）。模块划分：
//! - [`elf`]：ELF64 头身份（Machine）与动态段（NEEDED / RUNPATH / RPATH）；
//! - [`layout`]：`$ORIGIN` 相对 RUNPATH → 包内库子目录推导；
//! - [`resolve`]：NEEDED 解析顺序（运行布局三层 → `--lib-src` 三层 → 交叉
//!   工具链）与 sysroot 归一化（空或 `/` 不可用）；
//! - [`manifest`]：`MANIFEST-sha256.txt` 与 `FILE-COUNT.txt` 生成与校验；
//! - [`bundle`]：组装编排、fail-closed 校验集中、既有包静态校验与汇总行格式。
//!
//! 依赖只有 `sha2` 与 `thiserror`；不引入任何其他外部依赖。

pub mod bundle;
pub mod elf;
pub mod layout;
pub mod manifest;
pub mod resolve;
