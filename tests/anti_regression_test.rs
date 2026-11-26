//! 防劣化测试 - 检测空壳/虚假实现
//!
//! 本测试文件运行防劣化检测器，确保代码质量。

mod anti_regression;

use anti_regression::stub_detection::*;
use std::path::Path;

/// 测试项目中是否存在空壳实现
#[test]
fn test_no_stub_implementations_in_project() {
    let project_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let results = scan_project_crates(project_root).expect("Workspace source scan must succeed");

    // 输出到 stderr 供人工审查
    report_to_stderr(&results);

    // 只检查错误级别的问题，警告可以忽略
    let errors = error_count(&results);

    if errors > 0 {
        eprintln!("❌ 发现 {} 个空壳/虚假实现错误", errors);
        eprintln!("请修复以下问题后重新运行测试:");
        eprintln!("{}", format_results(&results));
    }

    // 注意：这里使用 assert 而不是 panic，确保测试失败时能输出有用信息
    assert_eq!(
        errors, 0,
        "发现 {} 个空壳/虚假实现错误，请查看 stderr 输出",
        errors
    );
}

/// 测试检测器本身是否正常工作
#[test]
fn test_detector_works_correctly() {
    // 验证检测器能检测到各种模式
    let test_cases = vec![
        ("let success = true;", true, "let_success_true"),
        ("let _ = true;", true, "let_underscore"),
        ("let _ = compute();", true, "let_underscore"),
        ("=> {}", true, "empty_match_arm"),
        ("#[allow(dead_code)]", true, "allow_dead_code"),
        ("todo!()", true, "todo_unimplemented"),
        ("unimplemented!()", true, "todo_unimplemented"),
    ];

    for (code, should_detect, expected_pattern) in test_cases {
        let content = format!("fn test() {{\n    {}\n}}", code);
        let results = scan_temp_file_for_test(&content);

        if should_detect {
            assert!(
                results.iter().any(|r| r.pattern == expected_pattern),
                "应该检测到模式 '{}' 在代码: {}",
                expected_pattern,
                code
            );
        } else {
            assert!(results.is_empty(), "不应该检测到任何模式在代码: {}", code);
        }
    }
}

/// 辅助函数：创建临时文件并扫描
fn scan_temp_file_for_test(content: &str) -> Vec<DetectionResult> {
    use std::io::Write;
    use tempfile::NamedTempFile;

    let mut temp_file = NamedTempFile::new().unwrap();
    temp_file.write_all(content.as_bytes()).unwrap();
    scan_file(temp_file.path()).expect("Temporary source fixture must be readable")
}
