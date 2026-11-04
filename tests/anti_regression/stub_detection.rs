//! 防劣化测试框架 - 检测空壳/虚假实现
//!
//! 本模块实现 AST 扫描，检测以下模式：
//! - `let success = true` 或 `let _ = true`（空壳实现）
//! - `let _ =`（忽略返回值）
//! - 空 match 分支 `=> {}`
//! - `#[allow(dead_code)]` 滥用
//!
//! 使用正则表达式进行 AST 扫描，检测结果输出到 stderr（不阻塞构建）

use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

type RegexRule = (Regex, &'static str, &'static str, Severity);

/// 检测结果
#[derive(Debug, Clone)]
pub struct DetectionResult {
    pub file: PathBuf,
    pub line: usize,
    pub pattern: String,
    pub message: String,
    pub severity: Severity,
}

/// 严重程度
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Severity {
    /// 警告 - 可能是合理的
    Warning,
    /// 错误 - 很可能是空壳实现
    Error,
}

/// 检测器配置
pub struct DetectorConfig {
    pub scan_warnings: bool,
    pub scan_errors: bool,
}

impl Default for DetectorConfig {
    fn default() -> Self {
        Self {
            scan_warnings: true,
            scan_errors: true,
        }
    }
}

/// 预编译的正则表达式（单行模式）
static LINE_REGEXES: LazyLock<Vec<RegexRule>> = LazyLock::new(|| {
    vec![
        // 模式1: let success = true 或 let _ = true（空壳实现）
        (
            Regex::new(r"let\s+(?:success|_|ok)\s*=\s*true").unwrap(),
            "let_success_true",
            "空壳实现: 变量被直接赋值为 true，没有实际逻辑",
            Severity::Error,
        ),
        // 模式2: let _ =（忽略返回值）
        (
            Regex::new(r"let\s+_\s*=").unwrap(),
            "let_underscore",
            "忽略返回值: 使用 let _ = 忽略了返回值",
            Severity::Warning,
        ),
        // 模式3: 空 match 分支 => {}
        (
            Regex::new(r"=>\s*\{\s*\}").unwrap(),
            "empty_match_arm",
            "空分支: match 分支为空，没有处理逻辑",
            Severity::Warning,
        ),
        // 模式4: #[allow(dead_code)] 滥用
        (
            Regex::new(r"#\[allow\(dead_code\)\]").unwrap(),
            "allow_dead_code",
            "dead_code 允许: 可能存在未使用的代码",
            Severity::Warning,
        ),
        // 模式5: todo!() 或 unimplemented!()
        (
            Regex::new(r"(?:todo|unimplemented)!\s*\(\s*\)").unwrap(),
            "todo_unimplemented",
            "未实现: 使用 todo!() 或 unimplemented!() 宏",
            Severity::Error,
        ),
    ]
});

/// 预编译的正则表达式（多行模式）
static BLOCK_REGEXES: LazyLock<Vec<RegexRule>> = LazyLock::new(|| {
    vec![
        // 模式6: 空函数体
        (
            Regex::new(r"(?s)fn\s+\w+\s*(?:<[^>]*>)?\s*\([^)]*\)\s*(?:->\s*[^{]+)?\s*\{\s*\}")
                .unwrap(),
            "empty_function",
            "空函数: 函数体为空",
            Severity::Error,
        ),
        // 模式7: 只返回 Ok(()) 的函数
        (
            Regex::new(r"(?s)fn\s+\w+[^{]*\{\s*Ok\(\(\)\)\s*\}").unwrap(),
            "only_ok",
            "可疑实现: 函数只返回 Ok(()), 没有实际逻辑",
            Severity::Warning,
        ),
        // 模式8: 只返回 true/false 的函数
        (
            Regex::new(r"(?s)fn\s+\w+[^{]*\{\s*(?:true|false)\s*\}").unwrap(),
            "only_bool",
            "可疑实现: 函数只返回布尔值，没有实际逻辑",
            Severity::Warning,
        ),
    ]
});

/// 扫描单个文件
pub fn scan_file(path: &Path) -> Vec<DetectionResult> {
    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return vec![],
    };

    let mut results = Vec::new();

    // 单行模式扫描
    for (line_num, line) in content.lines().enumerate() {
        let line = line.trim();

        // 跳过注释
        if line.starts_with("//") || line.starts_with("/*") || line.starts_with("*") {
            continue;
        }

        for (regex, pattern_name, message, severity) in LINE_REGEXES.iter() {
            if regex.is_match(line) {
                results.push(DetectionResult {
                    file: path.to_path_buf(),
                    line: line_num + 1,
                    pattern: pattern_name.to_string(),
                    message: message.to_string(),
                    severity: severity.clone(),
                });
            }
        }
    }

    // 多行模式扫描（使用 (?s) 标志匹配跨行内容）
    // 移除注释后再扫描
    let content_without_comments = remove_comments(&content);
    for (regex, pattern_name, message, severity) in BLOCK_REGEXES.iter() {
        for mat in regex.find_iter(&content_without_comments) {
            // 计算匹配位置对应的行号
            let line_num = content_without_comments[..mat.start()]
                .matches('\n')
                .count()
                + 1;
            results.push(DetectionResult {
                file: path.to_path_buf(),
                line: line_num,
                pattern: pattern_name.to_string(),
                message: message.to_string(),
                severity: severity.clone(),
            });
        }
    }

    results
}

/// 移除 Rust 代码中的注释
fn remove_comments(content: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut chars = content.chars().peekable();
    let mut in_string = false;

    while let Some(c) = chars.next() {
        if c == '"' && !in_string {
            in_string = true;
            result.push(c);
        } else if c == '"' && in_string {
            in_string = false;
            result.push(c);
        } else if !in_string && c == '/' && chars.peek() == Some(&'/') {
            // 单行注释
            chars.next(); // 跳过第二个 /
            for c in chars.by_ref() {
                if c == '\n' {
                    result.push(c);
                    break;
                }
            }
        } else if !in_string && c == '/' && chars.peek() == Some(&'*') {
            // 多行注释
            chars.next(); // 跳过 *
            while let Some(c) = chars.next() {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next(); // 跳过 /
                    break;
                }
                if c == '\n' {
                    result.push(c);
                }
            }
        } else {
            result.push(c);
        }
    }

    result
}

/// 扫描目录中的所有 Rust 文件
pub fn scan_directory(dir: &Path) -> Vec<DetectionResult> {
    let mut results = Vec::new();

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();

            if path.is_dir() {
                // 递归扫描子目录
                results.extend(scan_directory(&path));
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                results.extend(scan_file(&path));
            }
        }
    }

    results
}

/// 扫描项目中的所有 crate
pub fn scan_project_crates(project_root: &Path) -> Vec<DetectionResult> {
    let config = DetectorConfig::default();
    let crates_dir = project_root.join("crates");
    let src_dir = project_root.join("src");

    let mut results = Vec::new();

    if crates_dir.exists() {
        results.extend(scan_directory(&crates_dir));
    }

    if src_dir.exists() {
        results.extend(scan_directory(&src_dir));
    }

    results
        .into_iter()
        .filter(|result| match result.severity {
            Severity::Warning => config.scan_warnings,
            Severity::Error => config.scan_errors,
        })
        .collect()
}

/// 格式化检测结果为字符串
pub fn format_results(results: &[DetectionResult]) -> String {
    if results.is_empty() {
        return "✅ 未检测到空壳/虚假实现".to_string();
    }

    let mut output = String::new();
    output.push_str(&format!("⚠️  检测到 {} 个潜在问题:\n\n", results.len()));

    for result in results {
        let severity_icon = match result.severity {
            Severity::Error => "❌",
            Severity::Warning => "⚠️ ",
        };

        output.push_str(&format!(
            "{} {}:{} - {}\n",
            severity_icon,
            result.file.display(),
            result.line,
            result.message
        ));
        output.push_str(&format!("   模式: {}\n\n", result.pattern));
    }

    output
}

/// 输出检测结果到 stderr
pub fn report_to_stderr(results: &[DetectionResult]) {
    if !results.is_empty() {
        eprintln!("{}", format_results(results));
    }
}

/// 检查是否只有警告（没有错误）
pub fn has_only_warnings(results: &[DetectionResult]) -> bool {
    results.iter().all(|r| r.severity == Severity::Warning)
}

/// 获取错误数量
pub fn error_count(results: &[DetectionResult]) -> usize {
    results
        .iter()
        .filter(|r| r.severity == Severity::Error)
        .count()
}

/// 获取警告数量
pub fn warning_count(results: &[DetectionResult]) -> usize {
    results
        .iter()
        .filter(|r| r.severity == Severity::Warning)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    /// 创建临时 Rust 文件并扫描
    fn scan_temp_file(content: &str) -> Vec<DetectionResult> {
        let mut temp_file = NamedTempFile::new().unwrap();
        temp_file.write_all(content.as_bytes()).unwrap();
        scan_file(temp_file.path())
    }

    #[test]
    fn test_detect_let_success_true() {
        let content = r#"
fn process() {
    let success = true;
    // 其他代码
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 let success = true");
        assert_eq!(results[0].pattern, "let_success_true");
        assert_eq!(results[0].severity, Severity::Error);
    }

    #[test]
    fn test_detect_let_underscore_true() {
        let content = r#"
fn process() {
    let _ = true;
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 let _ = true");
        // 应该同时匹配 let_underscore 和 let_success_true
        assert!(results.len() >= 2, "应该匹配多个模式");
    }

    #[test]
    fn test_detect_let_underscore_assign() {
        let content = r#"
fn process() {
    let _ = some_function();
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 let _ = ...");
        assert!(results.iter().any(|r| r.pattern == "let_underscore"));
    }

    #[test]
    fn test_detect_empty_match_arm() {
        let content = r#"
fn process(input: i32) {
    match input {
        1 => println!("one"),
        2 => {},
        _ => println!("other"),
    }
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到空 match 分支");
        assert!(results.iter().any(|r| r.pattern == "empty_match_arm"));
    }

    #[test]
    fn test_detect_allow_dead_code() {
        let content = r#"
#[allow(dead_code)]
fn unused_function() {
    // 未使用的函数
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 #[allow(dead_code)]");
        assert!(results.iter().any(|r| r.pattern == "allow_dead_code"));
    }

    #[test]
    fn test_detect_todo_macro() {
        let content = r#"
fn not_implemented() {
    todo!()
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 todo!()");
        assert!(results.iter().any(|r| r.pattern == "todo_unimplemented"));
    }

    #[test]
    fn test_detect_unimplemented_macro() {
        let content = r#"
fn not_implemented() {
    unimplemented!()
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到 unimplemented!()");
        assert!(results.iter().any(|r| r.pattern == "todo_unimplemented"));
    }

    #[test]
    fn test_detect_empty_function() {
        let content = r#"
fn empty_function() {
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到空函数");
        assert!(results.iter().any(|r| r.pattern == "empty_function"));
    }

    #[test]
    fn test_detect_only_ok_return() {
        let content = r#"
fn do_nothing() -> Result<()> {
    Ok(())
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到只返回 Ok(()) 的函数");
        assert!(results.iter().any(|r| r.pattern == "only_ok"));
    }

    #[test]
    fn test_detect_only_bool_return() {
        let content = r#"
fn always_true() -> bool {
    true
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到只返回布尔值的函数");
        assert!(results.iter().any(|r| r.pattern == "only_bool"));
    }

    #[test]
    fn test_no_false_positive_on_comments() {
        let content = r#"
// let success = true;
// let _ = something();
fn real_function() {
    let result = compute();
    println!("{}", result);
}
"#;
        let results = scan_temp_file(content);
        assert!(results.is_empty(), "注释中的内容不应被检测");
    }

    #[test]
    fn test_severity_classification() {
        let content = r#"
fn process() {
    let success = true;
    let _ = some_function();
}
"#;
        let results = scan_temp_file(content);

        let errors: Vec<_> = results
            .iter()
            .filter(|r| r.severity == Severity::Error)
            .collect();
        let warnings: Vec<_> = results
            .iter()
            .filter(|r| r.severity == Severity::Warning)
            .collect();

        assert!(!errors.is_empty(), "应该有错误级别的检测结果");
        assert!(!warnings.is_empty(), "应该有警告级别的检测结果");
    }

    #[test]
    fn test_format_results_empty() {
        let results = vec![];
        let formatted = format_results(&results);
        assert!(formatted.contains("未检测到"));
    }

    #[test]
    fn test_format_results_with_issues() {
        let results = vec![DetectionResult {
            file: PathBuf::from("test.rs"),
            line: 10,
            pattern: "let_success_true".to_string(),
            message: "空壳实现".to_string(),
            severity: Severity::Error,
        }];
        let formatted = format_results(&results);
        assert!(formatted.contains("检测到 1 个潜在问题"));
        assert!(formatted.contains("test.rs:10"));
    }

    #[test]
    fn test_has_only_warnings() {
        let results = vec![DetectionResult {
            file: PathBuf::from("test.rs"),
            line: 1,
            pattern: "test".to_string(),
            message: "test".to_string(),
            severity: Severity::Warning,
        }];
        assert!(has_only_warnings(&results));

        let results_with_error = vec![DetectionResult {
            file: PathBuf::from("test.rs"),
            line: 1,
            pattern: "test".to_string(),
            message: "test".to_string(),
            severity: Severity::Error,
        }];
        assert!(!has_only_warnings(&results_with_error));
    }

    #[test]
    fn test_error_warning_counts() {
        let results = vec![
            DetectionResult {
                file: PathBuf::from("test.rs"),
                line: 1,
                pattern: "test".to_string(),
                message: "test".to_string(),
                severity: Severity::Error,
            },
            DetectionResult {
                file: PathBuf::from("test.rs"),
                line: 2,
                pattern: "test".to_string(),
                message: "test".to_string(),
                severity: Severity::Warning,
            },
            DetectionResult {
                file: PathBuf::from("test.rs"),
                line: 3,
                pattern: "test".to_string(),
                message: "test".to_string(),
                severity: Severity::Warning,
            },
        ];

        assert_eq!(error_count(&results), 1);
        assert_eq!(warning_count(&results), 2);
    }

    #[test]
    fn test_scan_real_project_files() {
        // 扫描项目中的实际文件，确保检测器不会崩溃
        let project_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let results = scan_project_crates(project_root);

        // 不检查结果数量，只确保不会 panic
        // 输出到 stderr 供人工审查
        report_to_stderr(&results);
    }

    #[test]
    fn test_multiple_patterns_in_one_line() {
        let content = r#"
fn process() {
    let success = true; let _ = compute();
}
"#;
        let results = scan_temp_file(content);
        // 应该检测到多个模式
        assert!(results.len() >= 2, "应该检测到多个模式");
    }

    #[test]
    fn test_complex_stub_implementation() {
        let content = r#"
pub async fn execute(&self, args: Value) -> Result<String> {
    let success = true;
    Ok("executed".to_string())
}
"#;
        let results = scan_temp_file(content);
        assert!(!results.is_empty(), "应该检测到复杂空壳实现");
        assert!(results.iter().any(|r| r.pattern == "let_success_true"));
    }
}
