//! 部署包清单：`MANIFEST-sha256.txt` 与 `FILE-COUNT.txt` 的生成与校验。
//!
//! 复刻 `deploy-bundle.sh:394-420` 的语义：
//! - FILE-COUNT.txt：包内文件数（不含两个清单文件自身），内容为数字 + 换行；
//! - MANIFEST-sha256.txt：`sha256sum` 格式清单（`<64 位十六进制>␠␠<相对路径>`），
//!   不列自身、列入 FILE-COUNT.txt；相对路径按 `LC_ALL=C sort`（UTF-8 字节序，
//!   与 Rust `str` 的 `Ord` 一致）定序；
//! - 条数校验：MANIFEST 条数 == 打包文件数 + 1（枚举比 PACKED_COUNT 多
//!   FILE-COUNT.txt 一条），不一致即 fail-closed；
//! - 自校验：逐行重算哈希比对，等价 `sha256sum --check --strict`。

use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use thiserror::Error;

/// 清单文件名。
pub const MANIFEST_NAME: &str = "MANIFEST-sha256.txt";
/// 文件数清单名。
pub const FILE_COUNT_NAME: &str = "FILE-COUNT.txt";
/// 台账硬上限同源的枚举安全上限：防止循环符号链接等异常布局。
const MAX_PACKED_FILES: usize = 100_000;

/// 清单操作错误。
#[derive(Debug, Error)]
pub enum ManifestError {
    /// 包目录遍历或文件读取失败。
    #[error("包内文件枚举/读取失败（{path}）: {source}")]
    Walk {
        /// 出错的路径。
        path: String,
        /// 底层 IO 错误。
        #[source]
        source: std::io::Error,
    },
    /// MANIFEST-sha256.txt 缺失。
    #[error("清单缺失: {0}")]
    ManifestMissing(String),
    /// FILE-COUNT.txt 缺失或内容不是数字。
    #[error("FILE-COUNT.txt 缺失或内容不是数字")]
    FileCountInvalid,
    /// 清单行不符合 sha256sum 格式（`--strict` 语义）。
    #[error("清单行格式非法（第 {line} 行）: {content}")]
    LineInvalid {
        /// 行号（1 起）。
        line: usize,
        /// 行内容。
        content: String,
    },
    /// 清单哈希与包内实际文件不符。
    #[error("清单自校验失败（sha256sum -c 未过）: {rel_path}")]
    HashMismatch {
        /// 不一致的文件相对路径。
        rel_path: String,
    },
    /// 清单条数与 FILE-COUNT 不一致（应为 FILE-COUNT+1）。
    #[error(
        "MANIFEST 条数({manifest})与 FILE-COUNT({packed})+1 不一致——枚举有缺口，拒绝校验通过（fail-closed）"
    )]
    CountMismatch {
        /// 清单条数。
        manifest: usize,
        /// FILE-COUNT 数。
        packed: u64,
    },
    /// 清单遗漏、重复或额外列出包内文件。
    #[error("MANIFEST 文件集合与包内实际文件不一致（清单 {listed} 项 / 实际 {actual} 项）")]
    InventoryMismatch {
        /// 清单声明的文件数（包含重复行）。
        listed: usize,
        /// 实际文件数（不包含 MANIFEST 自身）。
        actual: usize,
    },
}

/// 一个包内文件及其 SHA-256。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackedFile {
    /// 相对包根的路径（`/` 分隔，与 sha256sum/find 口径一致）。
    pub rel_path: String,
    /// 文件内容的 SHA-256（32 字节）。
    pub hash: [u8; 32],
}

impl PackedFile {
    /// `<64 位十六进制>␠␠<相对路径>` 行（sha256sum 文本模式）。
    #[must_use]
    pub fn manifest_line(&self) -> String {
        format!("{}  {}", hex(&self.hash), self.rel_path)
    }
}

/// 哈希的十六进制小写形式。
#[must_use]
pub fn hex(hash: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in hash {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// 单文件 SHA-256。
///
/// # Errors
/// 文件打开或读取失败时返回 [`ManifestError::Walk`]。
pub fn hash_file(path: &Path) -> Result<[u8; 32], ManifestError> {
    let mut file = fs::File::open(path).map_err(|source| ManifestError::Walk {
        path: path.display().to_string(),
        source,
    })?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(|source| ManifestError::Walk {
        path: path.display().to_string(),
        source,
    })?;
    Ok(hasher.finalize().into())
}

/// 递归枚举包内常规文件（跳过目录与符号链接，对齐 `find -type f` 默认 `-P`）；
/// `root` 是包根，相对路径一律相对它计算。
fn list_files(
    root: &Path,
    current: &Path,
    out: &mut Vec<String>,
    depth: usize,
) -> Result<(), ManifestError> {
    if depth > 64 {
        return Err(ManifestError::Walk {
            path: current.display().to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "目录嵌套过深（疑似循环）",
            ),
        });
    }
    if out.len() > MAX_PACKED_FILES {
        return Err(ManifestError::Walk {
            path: current.display().to_string(),
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "包内文件数超过安全上限"),
        });
    }
    let entries = fs::read_dir(current).map_err(|source| ManifestError::Walk {
        path: current.display().to_string(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| ManifestError::Walk {
            path: current.display().to_string(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| ManifestError::Walk {
            path: entry.path().display().to_string(),
            source,
        })?;
        if file_type.is_symlink() {
            // find -type f（默认 -P）不把符号链接算常规文件。
            continue;
        }
        if file_type.is_dir() {
            list_files(root, &entry.path(), out, depth + 1)?;
        } else {
            let rel = entry
                .path()
                .strip_prefix(root)
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| entry.path().to_string_lossy().replace('\\', "/"));
            out.push(rel);
        }
    }
    Ok(())
}

/// 枚举并按字节序定序（`LC_ALL=C sort` 语义）。
///
/// # Errors
/// 遍历失败时返回 [`ManifestError::Walk`]。
pub fn list_sorted(bundle_dir: &Path) -> Result<Vec<String>, ManifestError> {
    let mut files = Vec::new();
    list_files(bundle_dir, bundle_dir, &mut files, 0)?;
    files.sort();
    Ok(files)
}

/// 打包文件数：不含两个清单文件名（脚本 :396 的 `grep -v` 双排除）。
///
/// # Errors
/// 遍历失败时返回 [`ManifestError::Walk`]。
pub fn packed_count(bundle_dir: &Path) -> Result<u64, ManifestError> {
    Ok(list_sorted(bundle_dir)?
        .into_iter()
        .filter(|rel| rel != MANIFEST_NAME && rel != FILE_COUNT_NAME)
        .count() as u64)
}

/// 清单行集合：排除 MANIFEST 自身（脚本 :406 的 `! -name`），含 FILE-COUNT.txt。
///
/// # Errors
/// 遍历失败时返回 [`ManifestError::Walk`]。
pub fn manifest_rel_paths(bundle_dir: &Path) -> Result<Vec<String>, ManifestError> {
    Ok(list_sorted(bundle_dir)?
        .into_iter()
        .filter(|rel| rel != MANIFEST_NAME)
        .collect())
}

/// 清单校验报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestReport {
    /// FILE-COUNT.txt 的数字。
    pub packed_count: u64,
    /// 清单行数。
    pub manifest_lines: usize,
}

/// 校验既有部署包的清单（`deploy-verify` 与脚本自校验段共用）。
///
/// 校验内容：MANIFEST 存在且每行格式合法、逐行哈希重算一致、FILE-COUNT 存在
/// 且为数字、条数关系为 MANIFEST == FILE-COUNT + 1。
///
/// # Errors
/// 任一校验不满足时返回对应 [`ManifestError`]。
pub fn verify_bundle_manifest(bundle_dir: &Path) -> Result<ManifestReport, ManifestError> {
    let manifest_path = bundle_dir.join(MANIFEST_NAME);
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|_| ManifestError::ManifestMissing(manifest_path.display().to_string()))?;
    let lines: Vec<&str> = raw.lines().filter(|line| !line.is_empty()).collect();
    let mut listed_paths = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let (_, rel_path) = parse_line(line).ok_or_else(|| ManifestError::LineInvalid {
            line: index + 1,
            content: (*line).to_string(),
        })?;
        listed_paths.push(rel_path.strip_prefix("./").unwrap_or(rel_path).to_string());
    }
    let count_raw = fs::read_to_string(bundle_dir.join(FILE_COUNT_NAME))
        .map_err(|_| ManifestError::FileCountInvalid)?;
    let packed_count: u64 = count_raw
        .trim()
        .parse()
        .map_err(|_| ManifestError::FileCountInvalid)?;
    if packed_count.checked_add(1) != Some(lines.len() as u64) {
        return Err(ManifestError::CountMismatch {
            manifest: lines.len(),
            packed: packed_count,
        });
    }
    listed_paths.sort();
    let actual_paths = manifest_rel_paths(bundle_dir)?;
    if listed_paths != actual_paths {
        return Err(ManifestError::InventoryMismatch {
            listed: listed_paths.len(),
            actual: actual_paths.len(),
        });
    }
    for (index, line) in lines.iter().enumerate() {
        let (expected_hex, rel_path) = parse_line(line).ok_or(ManifestError::LineInvalid {
            line: index + 1,
            content: (*line).to_string(),
        })?;
        let actual =
            hash_file(&bundle_dir.join(rel_path.replace('/', std::path::MAIN_SEPARATOR_STR)))?;
        if hex(&actual) != expected_hex {
            return Err(ManifestError::HashMismatch {
                rel_path: rel_path.to_string(),
            });
        }
    }
    Ok(ManifestReport {
        packed_count,
        manifest_lines: lines.len(),
    })
}

/// 解析一行 `<64hex>␠␠<rel>`；格式不符返回 `None`。
#[must_use]
pub fn parse_line(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    if bytes.len() < 66 || bytes[64] != b' ' || bytes[65] != b' ' {
        return None;
    }
    let hash_part = &line[..64];
    let rel_part = &line[66..];
    if rel_part.is_empty() {
        return None;
    }
    if !hash_part
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some((hash_part, rel_part))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_bundle(dir: &Path, files: &[(&str, &[u8])]) {
        for (rel, content) in files {
            let path = dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create parent");
            }
            fs::write(&path, content).expect("write fixture");
        }
    }

    #[test]
    fn packed_count_excludes_both_manifest_names() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-count");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(
            &dir,
            &[
                ("bin/claw", b"a"),
                ("lib/libc.so.6", b"b"),
                (MANIFEST_NAME, b"stale"),
                (FILE_COUNT_NAME, b"stale"),
            ],
        );
        assert_eq!(packed_count(&dir).expect("count"), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_rel_paths_exclude_manifest_only() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-paths");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(
            &dir,
            &[
                ("bin/claw", b"a"),
                (MANIFEST_NAME, b"stale"),
                (FILE_COUNT_NAME, b"stale"),
            ],
        );
        let paths = manifest_rel_paths(&dir).expect("list");
        assert_eq!(paths, vec!["FILE-COUNT.txt", "bin/claw"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sorting_is_byte_order_matching_lc_all_c() {
        // LC_ALL=C：大写排在小写前、`/` 排在字母前（bin/ < config.example）。
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-sort");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(
            &dir,
            &[
                ("config/config.example.toml", b"c"),
                ("bin/claw", b"a"),
                ("lib/claw/libsqlite3.so.0", b"b"),
                ("Upper.so", b"d"),
            ],
        );
        let paths = list_sorted(&dir).expect("list");
        assert_eq!(
            paths,
            vec![
                "Upper.so",
                "bin/claw",
                "config/config.example.toml",
                "lib/claw/libsqlite3.so.0"
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_line_format_is_sha256sum_text_mode() {
        let packed = PackedFile {
            rel_path: "bin/claw".to_string(),
            hash: [0xAB; 32],
        };
        assert_eq!(
            packed.manifest_line(),
            format!("{}  bin/claw", "ab".repeat(32))
        );
        // parse_line 往返。
        assert_eq!(
            parse_line(&packed.manifest_line()),
            Some(("ab".repeat(32).as_str(), "bin/claw"))
        );
    }

    #[test]
    fn parse_line_rejects_malformed_rows() {
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("short"), None);
        assert_eq!(parse_line(&format!("{} bin/claw", "ab".repeat(32))), None); // 单空格
        assert_eq!(parse_line(&format!("{}  bin/claw", "zz".repeat(32))), None); // 非十六进制
        assert_eq!(parse_line(&format!("{}  ", "ab".repeat(32))), None); // 空路径
    }

    #[test]
    fn verify_bundle_manifest_roundtrip() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-verify-ok");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(
            &dir,
            &[
                ("bin/claw", b"claw-bytes"),
                ("lib/libc.so.6", b"libc-bytes"),
            ],
        );
        let count = packed_count(&dir).expect("count");
        fs::write(dir.join(FILE_COUNT_NAME), format!("{count}\n")).expect("write count");
        let mut lines = Vec::new();
        for rel in manifest_rel_paths(&dir).expect("list") {
            let hash = hash_file(&dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)))
                .expect("hash");
            lines.push(
                PackedFile {
                    rel_path: rel,
                    hash,
                }
                .manifest_line(),
            );
        }
        fs::write(dir.join(MANIFEST_NAME), lines.join("\n") + "\n").expect("write manifest");
        let report = verify_bundle_manifest(&dir).expect("verify");
        assert_eq!(report.packed_count, 2);
        assert_eq!(report.manifest_lines, 3);
        fs::write(dir.join("unlisted.txt"), b"extra").expect("unlisted file");
        assert!(
            verify_bundle_manifest(&dir).is_err(),
            "unlisted file accepted"
        );
        fs::remove_file(dir.join("unlisted.txt")).expect("remove extra");
        let valid_manifest = lines.join("\n") + "\n";
        lines[1] = lines[0].clone();
        fs::write(dir.join(MANIFEST_NAME), lines.join("\n") + "\n").expect("duplicate row");
        assert!(
            verify_bundle_manifest(&dir).is_err(),
            "duplicate row accepted"
        );
        fs::write(
            dir.join(MANIFEST_NAME),
            valid_manifest.replace("  ", "  ./"),
        )
        .expect("legacy relative paths");
        assert!(
            verify_bundle_manifest(&dir).is_ok(),
            "legacy ./ prefix rejected"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_rejects_file_count_overflow_without_panicking() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-overflow");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(&dir, &[(FILE_COUNT_NAME, b"18446744073709551615\n")]);
        fs::write(
            dir.join(MANIFEST_NAME),
            format!("{}  bin/claw\n", "0".repeat(64)),
        )
        .expect("manifest");
        assert!(matches!(
            verify_bundle_manifest(&dir),
            Err(ManifestError::CountMismatch { .. })
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_detects_tampered_content() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-verify-tamper");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(&dir, &[("bin/claw", b"original")]);
        fs::write(dir.join(FILE_COUNT_NAME), "1\n").expect("write count");
        let hash = hash_file(&dir.join("bin").join("claw")).expect("hash");
        let line = PackedFile {
            rel_path: "bin/claw".to_string(),
            hash,
        }
        .manifest_line();
        let count_hash = hash_file(&dir.join(FILE_COUNT_NAME)).expect("count hash");
        fs::write(
            dir.join(MANIFEST_NAME),
            format!("{}  {FILE_COUNT_NAME}\n{line}\n", hex(&count_hash)),
        )
        .expect("write manifest");
        // 篡改内容后自校验必须失败。
        fs::write(dir.join("bin").join("claw"), b"tampered").expect("tamper");
        let error = verify_bundle_manifest(&dir).expect_err("tamper must fail");
        assert!(
            matches!(error, ManifestError::HashMismatch { .. }),
            "got: {error:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_detects_count_mismatch() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-verify-count");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(&dir, &[("bin/claw", b"x")]);
        let hash = hash_file(&dir.join("bin").join("claw")).expect("hash");
        let line = PackedFile {
            rel_path: "bin/claw".to_string(),
            hash,
        }
        .manifest_line();
        fs::write(dir.join(MANIFEST_NAME), line + "\n").expect("manifest with 1 line");
        // FILE-COUNT 写 3：应满足 3+1=4 条，实际 1 条 → CountMismatch。
        fs::write(dir.join(FILE_COUNT_NAME), "3\n").expect("write count");
        let error = verify_bundle_manifest(&dir).expect_err("count mismatch");
        assert!(matches!(error, ManifestError::CountMismatch { .. }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verify_requires_manifest_present() {
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-verify-missing");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        let error = verify_bundle_manifest(&dir).expect_err("missing manifest");
        assert!(matches!(error, ManifestError::ManifestMissing(_)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlink_entries_are_not_counted_as_regular_files() {
        // find -type f（-P）不把符号链接算常规文件；清单与计数一致。
        let dir = std::env::temp_dir().join("claw-deploy-core-manifest-symlink");
        let _ = fs::remove_dir_all(&dir);
        make_bundle(&dir, &[("bin/claw", b"a")]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("bin/claw"), dir.join("link-to-claw"))
                .expect("symlink");
        }
        #[cfg(not(unix))]
        {
            // Windows 无符号链接等价物（junction 需要特权），此平台跳过本断言主体。
        }
        let paths = manifest_rel_paths(&dir).expect("list");
        assert_eq!(paths, vec!["bin/claw"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
