//! Cross-platform path normalization and security checks.

#[cfg(test)] // 仅下方测试专用的路径工具使用
use std::path::{Component, Path, PathBuf};

/// Normalize a path: resolve `~`, collapse `.` / `..`, normalize separators.
///
/// Returns an absolute `PathBuf`. Does NOT check filesystem existence.
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn normalize(raw: &str) -> PathBuf {
    let expanded = expand_tilde(raw);
    let path = PathBuf::from(expanded);

    let absolute = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };

    collapse_components(&absolute)
}

/// Expand `~` or `~/...` to the user's home directory.
#[cfg(test)] // 仅 normalize（测试专用）使用
fn expand_tilde(raw: &str) -> String {
    if raw == "~" {
        home_dir().to_string_lossy().to_string()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        format!("{}/{}", home_dir().display(), rest)
    } else {
        raw.to_string()
    }
}

/// Get the user's home directory, falling back to ".".
#[cfg(test)] // 仅 expand_tilde（测试专用链路）使用
fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Collapse `.` and `..` components without following symlinks.
#[cfg(test)] // 仅 normalize（测试专用）使用
fn collapse_components(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Check whether `candidate` is under `allowed_root`.
///
/// Both paths are normalized first. Returns `true` if `candidate` starts
/// with `allowed_root` (or equals it).
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn is_under(candidate: &str, allowed_root: &str) -> bool {
    let c = normalize(candidate);
    let r = normalize(allowed_root);
    c.starts_with(&r)
}

/// Check whether a path contains traversal sequences (`..`).
///
/// This is a fast string-level check; for full resolution use `normalize()`.
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn has_traversal(path: &str) -> bool {
    path.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_relative_makes_absolute() {
        let result = normalize("foo/bar");
        assert!(result.is_absolute());
        assert!(result.ends_with("foo/bar"));
    }

    #[test]
    fn normalize_strips_dot_components() {
        let result = normalize("./foo/./bar");
        assert!(result.ends_with("foo/bar"));
        assert!(!result.to_string_lossy().contains("/./"));
    }

    #[test]
    fn is_under_detects_containment() {
        let root = std::env::current_dir().unwrap();
        let root_str = root.to_string_lossy();
        assert!(is_under("foo/bar", &root_str));
    }

    #[test]
    fn has_traversal_detects_dotdot() {
        assert!(has_traversal("../etc/passwd"));
        assert!(has_traversal("foo/../../bar"));
        assert!(!has_traversal("foo/bar"));
    }

    #[test]
    fn normalize_tilde_expands() {
        let result = normalize("~/documents");
        let home = dirs::home_dir().unwrap();
        assert!(result.starts_with(&home));
    }
}
