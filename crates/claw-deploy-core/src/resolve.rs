//! NEEDED 共享库解析：bin 目录三层运行布局 → 各 `--lib-src` 三层 → 交叉工具链。
//!
//! 复刻 `deploy-bundle.sh:278-318` 的搜索顺序与 `:199-213` 的 sysroot 规则
//! （2026-11-18 真机预备修复：sysroot 空或 `/` 视为不可用——Debian 交叉 gcc 的
//! `-print-sysroot` 常返回 `/`，此时 `qemu -L /` 会去找 `/lib/ld-linux-aarch64.so.1`
//! 而命中的却是宿主机库）。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 解析成功的共享库来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryOrigin {
    /// bin 目录或 `--lib-src` 的运行布局三层之一。
    RunLayout { probe_dir: PathBuf },
    /// 交叉工具链 `-print-file-name` 兜底。
    CrossToolchain { gcc: String },
}

/// 一个 NEEDED soname 的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLibrary {
    /// soname。
    pub soname: String,
    /// 源文件路径（拷贝进包时解引用符号链接，对齐脚本 `cp -pL`）。
    pub source_path: PathBuf,
    /// 来源（错误消息与证据归因用）。
    pub origin: LibraryOrigin,
}

/// 探测目录清单：bin 目录自身运行布局三层 + 每个 `--lib-src` 目录同三层
/// （脚本 `PROBE_DIRS` 文本，:279-289）。
#[must_use]
pub fn probe_dirs(bin_dir: &Path, lib_src_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = vec![
        bin_dir.to_path_buf(),
        bin_dir.join("lib"),
        bin_dir.join("lib").join("claw"),
    ];
    for dir in lib_src_dirs {
        dirs.push(dir.clone());
        dirs.push(dir.join("lib"));
        dirs.push(dir.join("lib").join("claw"));
    }
    dirs
}

/// 在给定目录清单中按顺序找第一个含 `<dir>/<soname>` 常规文件的目录
/// （脚本探测循环，:294-299；不含交叉工具链兜底）。
#[must_use]
pub fn resolve_in_dirs(soname: &str, probe_dirs: &[PathBuf]) -> Option<PathBuf> {
    probe_dirs
        .iter()
        .map(|dir| dir.join(soname))
        .find(|candidate| candidate.is_file())
}

/// 解析一个 NEEDED soname：运行布局三层优先，未命中且交叉 gcc 可用时用
/// `-print-file-name` 兜底（脚本 :300-306）。
///
/// gcc 未命中时会原样回显输入名，须排除；gcc 不存在或执行失败时兜底不可用，
/// 与脚本 `command -v "$CROSS_GCC"` + `|| true` 语义一致。
#[must_use]
pub fn resolve_needed(
    soname: &str,
    probe_dirs: &[PathBuf],
    cross_gcc: &str,
) -> Option<ResolvedLibrary> {
    if let Some(path) = resolve_in_dirs(soname, probe_dirs) {
        return Some(ResolvedLibrary {
            soname: soname.to_string(),
            source_path: path,
            origin: LibraryOrigin::RunLayout {
                // 记录命中的探测目录（含 soname 文件名前的部分）。
                probe_dir: probe_dirs
                    .iter()
                    .find(|dir| dir.join(soname).is_file())
                    .cloned()
                    .unwrap_or_default(),
            },
        });
    }
    let path = cross_gcc_file_name(cross_gcc, soname)?;
    Some(ResolvedLibrary {
        soname: soname.to_string(),
        source_path: path,
        origin: LibraryOrigin::CrossToolchain {
            gcc: cross_gcc.to_string(),
        },
    })
}

/// 交叉 gcc `-print-file-name=<soname>` 兜底解析。
///
/// 返回 `None` 的条件与脚本一致：gcc 不存在/执行失败、输出为空、输出等于
/// 输入名（gcc 未命中时原样回显）、输出不是常规文件。
#[must_use]
pub fn cross_gcc_file_name(cross_gcc: &str, soname: &str) -> Option<PathBuf> {
    let output = Command::new(cross_gcc)
        .arg(format!("-print-file-name={soname}"))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let candidate = String::from_utf8_lossy(&output.stdout);
    let candidate = candidate.trim();
    if candidate.is_empty() || candidate == soname {
        return None;
    }
    let path = PathBuf::from(candidate);
    if path.is_file() { Some(path) } else { None }
}

/// 交叉 gcc `-print-sysroot` 解析（脚本 :200-202）。gcc 不可用时返回 `None`。
#[must_use]
pub fn cross_gcc_sysroot(cross_gcc: &str) -> Option<String> {
    let output = Command::new(cross_gcc)
        .arg("-print-sysroot")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout);
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// sysroot 归一化（脚本 :203-213 的 case 分支）：空串或 `/` 视为不可用；
/// 不是已存在的目录也视为不可用；其余按可用返回。
#[must_use]
pub fn normalize_sysroot(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw == "/" {
        return None;
    }
    let path = PathBuf::from(raw);
    if path.is_dir() { Some(path) } else { None }
}

/// 解析 qemu `-L` 前缀：显式 `--sysroot` 优先，否则由交叉 gcc `-print-sysroot`
/// 解析；两条路都过 [`normalize_sysroot`]（脚本 :199-213）。
#[must_use]
pub fn resolve_sysroot(explicit: Option<&str>, cross_gcc: &str) -> Option<PathBuf> {
    match explicit {
        Some(raw) if !raw.is_empty() => normalize_sysroot(raw),
        _ => cross_gcc_sysroot(cross_gcc).and_then(|ref raw| normalize_sysroot(raw)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(path, b"fake-lib-bytes").expect("write fake lib");
    }

    #[test]
    fn probe_dirs_order_is_bin_three_layers_then_lib_srcs() {
        let bin_dir = PathBuf::from("/b");
        let dirs = probe_dirs(&bin_dir, &[PathBuf::from("/l1"), PathBuf::from("/l2")]);
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/b"),
                PathBuf::from("/b/lib"),
                PathBuf::from("/b/lib/claw"),
                PathBuf::from("/l1"),
                PathBuf::from("/l1/lib"),
                PathBuf::from("/l1/lib/claw"),
                PathBuf::from("/l2"),
                PathBuf::from("/l2/lib"),
                PathBuf::from("/l2/lib/claw"),
            ]
        );
    }

    #[test]
    fn resolution_prefers_earliest_probe_dir() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-prefers");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        // bin 与 bin/lib/claw 都有同名库：bin（第一个探测目录）胜出。
        touch(&bin.join("libc.so.6"));
        touch(&bin.join("lib").join("claw").join("libc.so.6"));
        let dirs = probe_dirs(&bin, &[]);
        let resolved = resolve_in_dirs("libc.so.6", &dirs).expect("resolves");
        assert_eq!(resolved, bin.join("libc.so.6"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolution_falls_through_to_lib_claw_layer() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-layer");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        // 只有 bin/lib/claw 有（真实运行布局）。
        touch(&bin.join("lib").join("claw").join("libsqlite3.so.0"));
        let dirs = probe_dirs(&bin, &[]);
        let resolved = resolve_in_dirs("libsqlite3.so.0", &dirs).expect("resolves");
        assert_eq!(
            resolved,
            bin.join("lib").join("claw").join("libsqlite3.so.0")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolution_uses_lib_src_after_bin_layout_misses() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-libsrc");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let lib_src = root.join("sysroot");
        touch(&lib_src.join("lib").join("claw").join("libm.so.6"));
        let dirs = probe_dirs(&bin, std::slice::from_ref(&lib_src));
        let resolved = resolve_in_dirs("libm.so.6", &dirs).expect("resolves");
        assert_eq!(resolved, lib_src.join("lib").join("claw").join("libm.so.6"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unresolved_soname_returns_none() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-none");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).expect("create bin");
        let dirs = probe_dirs(&bin, &[]);
        assert_eq!(resolve_in_dirs("libmissing.so.9", &dirs), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_cross_gcc_disables_toolchain_fallback() {
        // 宿主上不存在的 gcc：兜底如实不可用（脚本 command -v 语义）。
        assert_eq!(
            cross_gcc_file_name("definitely-not-a-real-cross-gcc-ts1", "libc.so.6"),
            None
        );
        assert_eq!(
            cross_gcc_sysroot("definitely-not-a-real-cross-gcc-ts1"),
            None
        );
    }

    #[test]
    fn resolve_needed_reports_run_layout_origin() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-origin");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        touch(&bin.join("lib").join("claw").join("libz.so.1"));
        let dirs = probe_dirs(&bin, &[]);
        let resolved = resolve_needed("libz.so.1", &dirs, "definitely-not-a-real-cross-gcc-ts1")
            .expect("resolves");
        assert_eq!(
            resolved.origin,
            LibraryOrigin::RunLayout {
                probe_dir: bin.join("lib").join("claw")
            }
        );
        assert_eq!(
            resolved.source_path,
            bin.join("lib").join("claw").join("libz.so.1")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_needed_none_when_everywhere_misses() {
        let root = std::env::temp_dir().join("claw-deploy-core-resolve-all-miss");
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).expect("create bin");
        let dirs = probe_dirs(&bin, &[]);
        assert_eq!(
            resolve_needed(
                "libmissing.so.9",
                &dirs,
                "definitely-not-a-real-cross-gcc-ts1"
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sysroot_slash_and_empty_and_missing_dir_are_unusable() {
        // 当前脚本实测规则（2026-11-18 修复）：空、"/"、非目录都不可用。
        assert_eq!(normalize_sysroot(""), None);
        assert_eq!(normalize_sysroot("/"), None);
        assert_eq!(normalize_sysroot("/no/such/sysroot-ts1"), None);
        // 存在的目录（绝对路径）才可用。
        let root = std::env::temp_dir().join("claw-deploy-core-sysroot-ok");
        std::fs::create_dir_all(&root).expect("create dir");
        assert_eq!(
            normalize_sysroot(&root.to_string_lossy()),
            Some(root.clone())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sysroot_explicit_wins_over_gcc() {
        let root = std::env::temp_dir().join("claw-deploy-core-sysroot-explicit");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create dir");
        let resolved = resolve_sysroot(
            Some(&root.to_string_lossy()),
            "definitely-not-a-real-cross-gcc-ts1",
        );
        assert_eq!(resolved, Some(root.clone()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sysroot_explicit_slash_falls_back_to_unavailable() {
        // 显式给出 "/" 也按不可用处理（脚本 case 分支不区分来源）。
        assert_eq!(
            resolve_sysroot(Some("/"), "definitely-not-a-real-cross-gcc-ts1"),
            None
        );
    }
}
