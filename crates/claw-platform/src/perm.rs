//! File permission checking.
//!
//! On Unix: checks mode bits (read/write/execute for user/group/other).
//! On Windows: stubs (always returns true for checks, since Windows ACL
//! is fundamentally different and not relevant for embedded Linux target).

/// Check if a path is readable by the current user.
///
/// On Windows this always returns `true` (stub).
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn is_readable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o444 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

/// Check if a path is writable by the current user.
///
/// On Windows this always returns `true` (stub).
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn is_writable(path: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o222 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

/// Get Unix file mode bits (returns `None` on Windows).
#[cfg(test)] // 生产代码未调用，仅本文件测试使用
#[must_use]
pub fn unix_mode(path: &std::path::Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).ok().map(|m| m.permissions().mode())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn readable_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        fs::write(&file, "hello").unwrap();
        assert!(is_readable(&file));
    }

    #[test]
    fn writable_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        fs::write(&file, "hello").unwrap();
        assert!(is_writable(&file));
    }

    #[test]
    fn non_existent_is_not_readable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_readable(&dir.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_mode_returns_bits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        fs::write(&file, "hello").unwrap();
        let mode = unix_mode(&file);
        assert!(mode.is_some());
    }
}
