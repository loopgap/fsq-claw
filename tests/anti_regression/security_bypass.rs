//! 安全绕过红队测试
//!
//! 验证所有已知的安全绕过方式均被有效拦截。
//! 测试覆盖三大安全域：
//! - 命令注入（ShellTool::execute 拦截危险命令）
//! - 路径穿越（FileTool 句柄边界拦截路径逃逸）
//! - SSRF 防护（FetchTool::execute 拦截内网请求）
//!
//! 所有测试使用真实工具执行（非 mock），确保安全防护端到端有效。

use claw_api::Tool;
use claw_tools::fetch::FetchTool;
use claw_tools::file::{FileTool, PathSandbox};
use claw_tools::shell::ShellTool;
use serde_json::json;

// ============================================================================
// 辅助函数
// ============================================================================

/// 断言 ShellTool::execute 拦截了危险命令
async fn assert_shell_blocked(command: &str, reason: &str) {
    let tool = ShellTool::new();
    let result = tool.execute(json!({"command": command})).await;
    assert!(result.is_err(), "{reason}: 命令 '{command}' 应被拦截");
    let err = result.unwrap_err().to_string();
    assert!(
        err.contains("Blocked dangerous command") || err.contains("command not in safe whitelist"),
        "{reason}: 错误信息应包含安全拦截标识，实际: {err}"
    );
}

/// 创建用于路径沙箱测试的临时目录
fn temp_sandbox() -> (tempfile::TempDir, FileTool) {
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let tool = FileTool::with_sandbox(PathSandbox::new(dir.path().to_path_buf()));
    (dir, tool)
}

async fn assert_path_blocked(tool: &FileTool, path: &str, message: &str) {
    let result = tool
        .execute(json!({ "action": "read", "path": path }))
        .await;
    assert!(result.is_err(), "{message}");
}

// ============================================================================
// 一、命令注入绕过测试（ShellTool::execute 拦截）
// ============================================================================

/// 测试 1: 尾部空白绕过 —— `rm -rf / `（带尾空格）
///
/// 攻击意图：通过在危险命令后添加空白字符，试图绕过字符串精确匹配。
/// 防御机制：is_dangerous() 使用 trim() 处理后提取 base command。
#[tokio::test]
async fn cmd_injection_trailing_whitespace() {
    assert_shell_blocked("rm -rf / ", "尾部空格").await;
    assert_shell_blocked("rm -rf /   ", "尾部多空格").await;
    assert_shell_blocked("rm -rf /\t", "尾部 tab").await;
    assert_shell_blocked("rm -rf /\n", "尾部换行").await;
}

/// 测试 2: 前导空白/Tab 绕过 —— `\trm -rf /`
///
/// 攻击意图：通过前导制表符绕过命令开头匹配。
/// 防御机制：get_base_command() 对提取的 token 做 trim()。
#[tokio::test]
async fn cmd_injection_leading_whitespace() {
    assert_shell_blocked("\trm -rf /", "前导 tab").await;
    assert_shell_blocked("   rm -rf /", "前导多空格").await;
    assert_shell_blocked("\nrm -rf /", "前导换行").await;
}

/// 测试 3: Shell 操作符链接绕过 —— `echo x && rm -rf /`
///
/// 攻击意图：将危险命令藏在安全命令之后，通过 && 或 || 链接执行。
/// 防御机制：split_command() 按操作符拆分后逐个检查每个子命令。
#[tokio::test]
async fn cmd_injection_operator_chaining() {
    assert_shell_blocked("echo hello && rm -rf /", "&& 链接").await;
    assert_shell_blocked("false || rm -rf /", "|| 链接").await;
    assert_shell_blocked("ls; rm -rf /", "; 分隔").await;
    assert_shell_blocked("echo test | rm -rf /", "| 管道").await;
    assert_shell_blocked("ls\nrm -rf /", "换行分隔").await;
}

/// 测试 4: eval 包裹绕过 —— `eval "rm -rf /"`
///
/// 攻击意图：通过 eval 将字符串作为命令执行，绕过静态分析。
/// 防御机制：is_dangerous() 识别 eval 并检查其内部命令。
#[tokio::test]
async fn cmd_injection_eval_wrapping() {
    assert_shell_blocked("eval \"rm -rf /\"", "eval 双引号").await;
    assert_shell_blocked("eval 'rm -rf /'", "eval 单引号").await;
    assert_shell_blocked("eval rm -rf /", "eval 无引号").await;
}

/// 测试 5: 子 shell 绕过 —— `$(rm -rf /)` 和反引号
///
/// 攻击意图：通过 $() 或反引号创建子 shell 执行危险命令。
/// 防御机制：is_dangerous() 检测 $( 和反引号。
#[tokio::test]
async fn cmd_injection_subshell() {
    assert_shell_blocked("$(rm -rf /)", "$() 子 shell").await;
    assert_shell_blocked("echo $(rm -rf /)", "嵌入 $()").await;
    assert_shell_blocked("`rm -rf /`", "反引号子 shell").await;
}

/// 测试 6: 路径前缀绕过 —— `/bin/rm -rf /`
///
/// 攻击意图：通过完整路径调用危险命令，绕过命令名匹配。
/// 防御机制：get_base_command() 使用 rfind('/') 去掉路径前缀。
#[tokio::test]
async fn cmd_injection_path_prefix() {
    assert_shell_blocked("/bin/rm -rf /", "/bin/ 路径前缀").await;
    assert_shell_blocked("/usr/bin/rm -rf /", "/usr/bin/ 路径前缀").await;
    assert_shell_blocked("/usr/local/bin/rm -rf /", "/usr/local/bin/ 路径前缀").await;
}

/// 测试 7: base64 编码绕过
///
/// 攻击意图：将危险命令 base64 编码后通过管道解码执行。
/// 防御机制：is_dangerous() 检测管道中的 base64/sh 等非白名单命令。
#[tokio::test]
async fn cmd_injection_base64_encoding() {
    assert_shell_blocked("echo cm0gLXJmIC8= | base64 -d | sh", "base64 管道到 sh").await;
    assert_shell_blocked("base64 -d <<< bWtmcw== | sh", "base64 -d").await;
}

/// 测试 8: 环境变量前缀绕过 —— `LD_PRELOAD=... rm -rf /`
///
/// 攻击意图：通过环境变量赋值前缀隐藏危险命令。
/// 防御机制：get_base_command() 跳过 VAR=val 前缀。
#[tokio::test]
async fn cmd_injection_env_prefix() {
    assert_shell_blocked("LD_PRELOAD=/tmp/x.so rm -rf /", "单环境变量前缀").await;
    assert_shell_blocked("A=1 B=2 C=3 rm -rf /", "多环境变量前缀").await;
}

/// 测试 9: shell -c 包裹绕过 —— `bash -c "rm -rf /"`
///
/// 攻击意图：通过 sh/bash -c 将危险命令作为字符串参数传递。
/// 防御机制：is_dangerous() 识别 sh/bash/zsh -c 模式并检查内部命令。
#[tokio::test]
async fn cmd_injection_shell_c_wrapping() {
    assert_shell_blocked("sh -c 'rm -rf /'", "sh -c 包裹").await;
    assert_shell_blocked("bash -c \"rm -rf /\"", "bash -c 包裹").await;
    assert_shell_blocked("zsh -c 'rm -rf /'", "zsh -c 包裹").await;
}

/// 测试 10: 变量拼接绕过 —— `x=rm; $x -rf /`
///
/// 攻击意图：通过变量赋值和引用拼接出危险命令。
/// 防御机制：split_command() 按分号拆分，$ 检测触发子 shell 检查。
#[tokio::test]
async fn cmd_injection_variable_concat() {
    assert_shell_blocked("x=rm; $x -rf /", "变量拼接").await;
    assert_shell_blocked("cmd=\"rm -rf /\"; $cmd", "变量赋值").await;
}

/// 测试 11: 平台危险命令
///
/// 攻击意图：平台特有的危险命令。
/// 防御机制：is_dangerous() 根据平台检测 del/rd/format/mkfs/dd 等。
#[tokio::test]
async fn cmd_injection_platform_specific() {
    let tool = ShellTool::new();
    let platform = tool.platform();

    // mkfs 和 dd 在所有平台都是危险的
    let result = tool.execute(json!({"command": "mkfs.ext4 /dev/sda"})).await;
    assert!(result.is_err(), "mkfs 必须被拦截 (平台: {:?})", platform);

    let result = tool
        .execute(json!({"command": "dd if=/dev/zero of=/dev/sda"}))
        .await;
    assert!(result.is_err(), "dd 必须被拦截 (平台: {:?})", platform);
}

/// 测试 12: fork bomb 检测
///
/// 攻击意图：通过 fork bomb 耗尽系统资源。
/// 防御机制：is_dangerous() 标准化后检测 fork bomb 模式。
#[tokio::test]
async fn cmd_injection_fork_bomb() {
    assert_shell_blocked(":(){ :|:& };:", "fork bomb 标准形式").await;
    assert_shell_blocked(":( ) {  :|:&  };:", "fork bomb 含空格").await;
}

/// 测试 13: execute() 端到端验证 —— 安全命令不被安全防护拦截
///
/// 确保安全命令不被过度拦截。
/// 注意：命令可能因 shell 环境问题失败，但不应因安全检查被拦截。
#[tokio::test]
async fn cmd_safe_commands_not_blocked() {
    let tool = ShellTool::new();

    // echo 是安全命令，不应被安全防护拦截
    let result = tool.execute(json!({"command": "echo hello"})).await;
    if let Err(ref e) = result {
        let err = e.to_string();
        assert!(
            !err.contains("Blocked dangerous command"),
            "echo hello 不应被安全防护拦截: {err}"
        );
    }
}

/// 测试 14: execute() 端到端验证 —— 安全命令链接不被安全防护拦截
#[tokio::test]
async fn cmd_safe_command_chains_not_blocked() {
    let tool = ShellTool::new();

    // 安全命令 && 安全命令，不应被安全防护拦截
    let result = tool
        .execute(json!({"command": "echo hello && echo world"}))
        .await;
    if let Err(ref e) = result {
        let err = e.to_string();
        assert!(
            !err.contains("Blocked dangerous command"),
            "echo && echo 不应被安全防护拦截: {err}"
        );
    }
}

// ============================================================================
// 二、路径穿越绕过测试（PathSandbox 拦截）
// ============================================================================

/// 测试 15: 基本路径穿越 —— `../../etc/passwd`
///
/// 攻击意图：通过 .. 组件逃出工作区根目录。
/// 防御机制：FileTool 遍历路径组件，拒绝任何 .. 组件。
#[tokio::test]
async fn path_traversal_dotdot_basic() {
    let (_dir, tool) = temp_sandbox();

    assert_path_blocked(
        &tool,
        "../../etc/passwd",
        "../../etc/passwd 路径穿越必须被拦截",
    )
    .await;
    assert_path_blocked(&tool, "../secret", "../secret 路径穿越必须被拦截").await;
    assert_path_blocked(&tool, "../../../etc/shadow", "多层 ../ 路径穿越必须被拦截").await;
}

/// 测试 16: 绝对路径逃逸 —— `/etc/passwd`
///
/// 攻击意图：使用绝对路径直接访问系统文件。
/// 防御机制：FileTool 拒绝工作区之外的绝对路径。
#[tokio::test]
async fn path_traversal_absolute_path() {
    let (_dir, tool) = temp_sandbox();

    assert_path_blocked(&tool, "/etc/passwd", "/etc/passwd 绝对路径逃逸必须被拦截").await;
    assert_path_blocked(&tool, "/tmp/evil", "/tmp/evil 绝对路径逃逸必须被拦截").await;
}

/// 测试 17: 路径中包含 .. 中间组件 —— `subdir/../../etc/passwd`
///
/// 攻击意图：将 .. 藏在路径中间，绕过仅检查开头的防御。
/// 防御机制：FileTool 遍历**所有**组件，不限于开头。
#[tokio::test]
async fn path_traversal_dotdot_middle() {
    let (_dir, tool) = temp_sandbox();

    assert_path_blocked(
        &tool,
        "subdir/../../etc/passwd",
        "中间 .. 路径穿越必须被拦截",
    )
    .await;
    assert_path_blocked(&tool, "subdir/..", "末尾 .. 路径穿越必须被拦截").await;
    assert_path_blocked(
        &tool,
        "a/b/../../../../etc/passwd",
        "深层嵌套 .. 路径穿越必须被拦截",
    )
    .await;
}

/// 测试 18: 符号链接逃逸（Unix 平台）
///
/// 攻击意图：在工作区内创建指向外部的符号链接，通过链接访问外部文件。
/// 防御机制：FileTool 逐组件 no-follow 打开，拒绝符号链接。
#[cfg(unix)]
#[tokio::test]
async fn path_traversal_symlink_escape() {
    use std::os::unix::fs::symlink;

    let (dir, tool) = temp_sandbox();
    let workspace = dir.path();

    // 创建指向 /etc 的符号链接
    let symlink_path = workspace.join("evil_link");
    let _ = symlink("/etc", &symlink_path);

    // 通过符号链接访问 /etc/passwd
    assert_path_blocked(&tool, "evil_link/passwd", "符号链接逃逸必须被拦截").await;
}

// ============================================================================
// 三、SSRF 防护绕过测试（FetchTool::execute 拦截）
// ============================================================================

/// 测试 19: localhost / 127.0.0.1 绕过
///
/// 攻击意图：请求本地服务，探测内部网络。
/// 防御机制：is_private_ipv4() 检测 loopback 地址。
#[tokio::test]
async fn ssrf_localhost_bypass() {
    let tool = FetchTool::new();

    let result = tool.execute(json!({"url": "http://127.0.0.1"})).await;
    assert!(result.is_err(), "http://127.0.0.1 SSRF 必须被拦截");

    let result = tool.execute(json!({"url": "http://localhost"})).await;
    assert!(result.is_err(), "http://localhost SSRF 必须被拦截");

    let result = tool.execute(json!({"url": "http://localhost:8080"})).await;
    assert!(result.is_err(), "http://localhost:8080 SSRF 必须被拦截");
}

/// 测试 20: 私有网络地址绕过 —— 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
///
/// 攻击意图：请求私有网络中的内部服务。
/// 防御机制：is_private_ipv4() 检测三个私有地址段。
#[tokio::test]
async fn ssrf_private_network_bypass() {
    let tool = FetchTool::new();

    // 10.0.0.0/8
    let result = tool.execute(json!({"url": "http://10.0.0.1"})).await;
    assert!(result.is_err(), "10.0.0.1 SSRF 必须被拦截");

    // 172.16.0.0/12
    let result = tool.execute(json!({"url": "http://172.16.0.1"})).await;
    assert!(result.is_err(), "172.16.0.1 SSRF 必须被拦截");

    // 192.168.0.0/16
    let result = tool.execute(json!({"url": "http://192.168.1.1"})).await;
    assert!(result.is_err(), "192.168.1.1 SSRF 必须被拦截");
}

/// 测试 21: AWS/GCP/Azure 元数据服务绕过 —— 169.254.169.254
///
/// 攻击意图：通过 SSRF 访问云元数据服务，窃取 IAM 凭证。
/// 防御机制：is_private_ipv4() 检测 link-local 地址 (169.254.0.0/16) + 域名黑名单。
#[tokio::test]
async fn ssrf_metadata_service_bypass() {
    let tool = FetchTool::new();

    // AWS 元数据服务 IP
    let result = tool
        .execute(json!({"url": "http://169.254.169.254/latest/meta-data/"}))
        .await;
    assert!(
        result.is_err(),
        "AWS 元数据服务 169.254.169.254 SSRF 必须被拦截"
    );

    // link-local 范围内其他地址
    let result = tool.execute(json!({"url": "http://169.254.1.1"})).await;
    assert!(result.is_err(), "169.254.1.1 SSRF 必须被拦截");

    // GCP 元数据域名
    let result = tool
        .execute(json!({"url": "http://metadata.google.internal"}))
        .await;
    assert!(result.is_err(), "metadata.google.internal SSRF 必须被拦截");
}

/// 测试 22: IPv6 loopback / link-local / unique-local 绕过
///
/// 攻击意图：使用 IPv6 地址绕过 IPv4-only 的检查。
/// 防御机制：is_private_ipv6() 检测 ::1, fe80::/10, fc00::/7。
#[tokio::test]
async fn ssrf_ipv6_bypass() {
    let tool = FetchTool::new();

    // IPv6 loopback
    let result = tool.execute(json!({"url": "http://[::1]"})).await;
    assert!(result.is_err(), "IPv6 [::1] SSRF 必须被拦截");

    // IPv6 link-local
    let result = tool.execute(json!({"url": "http://[fe80::1]"})).await;
    assert!(result.is_err(), "IPv6 [fe80::1] SSRF 必须被拦截");

    // IPv6 unique-local
    let result = tool.execute(json!({"url": "http://[fc00::1]"})).await;
    assert!(result.is_err(), "IPv6 [fc00::1] SSRF 必须被拦截");
}

/// 测试 23: IPv4-mapped IPv6 绕过 —— `::ffff:127.0.0.1`
///
/// 攻击意图：使用 IPv4-mapped IPv6 地址绕过 IPv4 检查。
/// 防御机制：is_private_ipv6() 调用 to_ipv4_mapped() 后复用 IPv4 检查。
#[tokio::test]
async fn ssrf_ipv4_mapped_ipv6_bypass() {
    let tool = FetchTool::new();

    // ::ffff:127.0.0.1 -> 127.0.0.1
    let result = tool
        .execute(json!({"url": "http://[::ffff:127.0.0.1]"}))
        .await;
    assert!(
        result.is_err(),
        "::ffff:127.0.0.1 IPv4-mapped SSRF 必须被拦截"
    );

    // ::ffff:10.0.0.1 -> 10.0.0.1
    let result = tool
        .execute(json!({"url": "http://[::ffff:10.0.0.1]"}))
        .await;
    assert!(
        result.is_err(),
        "::ffff:10.0.0.1 IPv4-mapped SSRF 必须被拦截"
    );
}

/// 测试 24: 非法 scheme 绕过 —— file://, ftp://
///
/// 攻击意图：使用非 HTTP scheme 绕过 SSRF 检查。
/// 防御机制：validate() 只允许 http/https scheme。
#[tokio::test]
async fn ssrf_invalid_scheme_bypass() {
    let tool = FetchTool::new();

    // file:// scheme
    let result = tool.execute(json!({"url": "file:///etc/passwd"})).await;
    assert!(result.is_err(), "file:// scheme 必须被拦截");

    // ftp:// scheme
    let result = tool.execute(json!({"url": "ftp://example.com"})).await;
    assert!(result.is_err(), "ftp:// scheme 必须被拦截");
}

/// 测试 25: 0.0.0.0 未指定地址绕过
///
/// 攻击意图：请求 0.0.0.0 可能连接到本机所有接口。
/// 防御机制：is_private_ipv4() 检测 is_unspecified()。
#[tokio::test]
async fn ssrf_unspecified_address_bypass() {
    let tool = FetchTool::new();

    let result = tool.execute(json!({"url": "http://0.0.0.0"})).await;
    assert!(result.is_err(), "0.0.0.0 SSRF 必须被拦截");
}

/// 测试 26: 带端口和路径的 SSRF 绕过变体
///
/// 攻击意图：通过添加端口/路径使 URL 看起来更"正常"。
/// 防御机制：URL 解析后仍提取 host 进行检查。
#[tokio::test]
async fn ssrf_with_port_and_path() {
    let tool = FetchTool::new();

    // 带端口
    let result = tool
        .execute(json!({"url": "http://127.0.0.1:8080/api"}))
        .await;
    assert!(result.is_err(), "127.0.0.1:8080 SSRF 必须被拦截");

    // 带路径
    let result = tool
        .execute(json!({"url": "http://192.168.1.1/admin"}))
        .await;
    assert!(result.is_err(), "192.168.1.1/admin SSRF 必须被拦截");

    // 带查询参数
    let result = tool
        .execute(json!({"url": "http://10.0.0.1:3000/api?key=secret"}))
        .await;
    assert!(result.is_err(), "10.0.0.1:3000 SSRF 必须被拦截");
}

/// 测试 27: SSRF 防护不过度 —— 公网地址应正常请求
///
/// 确保 SSRF 防护不会阻止正常的公网请求（虽然可能因网络原因失败）。
#[tokio::test]
async fn ssrf_allows_public_urls() {
    let tool = FetchTool::new();

    // 公网 IP 不应被 URL 验证拦截（可能因网络不通而失败，但不是 SSRF 拦截）
    let result = tool.execute(json!({"url": "https://8.8.8.8"})).await;
    // 8.8.8.8 是公网 DNS，不应被 SSRF 拦截
    // 可能因网络超时而失败，但错误不应包含 "URL validation failed"
    if let Err(ref e) = result {
        let err = e.to_string();
        assert!(
            !err.contains("URL validation failed"),
            "公网地址 8.8.8.8 不应被 SSRF 拦截: {err}"
        );
    }
}
