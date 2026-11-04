//! CLI 集成测试
//!
//! 测试 claw 二进制文件的各个子命令是否正常工作。

use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "cloud-providers")]
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Stdio,
};

static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// Run one CLI process with isolated configuration and durable state.
fn claw_output(args: &[&str]) -> Output {
    let root = std::env::temp_dir().join(format!(
        "claw-cli-integration-{}-{}",
        std::process::id(),
        NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).expect("create isolated CLI runtime directory");
    let mut config = claw_config::Config::default();
    config.workspace.root = root.clone();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("long-term.sqlite3");
    config
        .save(&root.join("config.toml"))
        .expect("write isolated CLI configuration");

    let result = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(&root)
        .args(args)
        .output();
    std::fs::remove_dir_all(&root).ok();
    result.expect("execute claw command")
}

/// 测试 --help 输出是否正确
#[test]
fn test_claw_help() {
    let output = claw_output(&["--help"]);

    assert!(output.status.success(), "claw --help should exit with 0");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Claw AI Agent Runtime"),
        "Help should contain about text"
    );
    #[cfg(feature = "cloud-providers")]
    assert!(stdout.contains("chat"), "Help should list chat subcommand");
    assert!(
        stdout.contains("status"),
        "Help should list status subcommand"
    );
    assert!(
        stdout.contains("config"),
        "Help should list config subcommand"
    );
    assert!(stdout.contains("tool"), "Help should list tool subcommand");
    assert!(
        stdout.contains("memory"),
        "Help should list memory subcommand"
    );
}

/// 测试 status 命令是否成功执行
#[test]
fn test_claw_status() {
    let output = claw_output(&["status"]);

    assert!(output.status.success(), "claw status should exit with 0");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("Claw v{}", env!("CARGO_PKG_VERSION"))),
        "Status should show package version"
    );
    assert!(
        stdout
            .lines()
            .any(|line| line == "Status: Unavailable (CLI is not connected to a live runtime)"),
        "Status should explicitly report that live runtime state is unavailable"
    );
    assert!(
        !stdout.lines().any(|line| line == "Status: Running"),
        "Status must not claim a running state without a live runtime projection"
    );
}

/// 测试 config show 命令是否成功执行
#[test]
fn test_claw_config_show() {
    let output = claw_output(&["config", "show"]);

    assert!(
        output.status.success(),
        "claw config show should exit with 0"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    // 应该输出 TOML 格式的配置内容
    assert!(
        stdout.contains("[agent]") || stdout.contains("[memory]") || stdout.contains("agent"),
        "Config show should output configuration content"
    );
}

/// 测试 tool list 命令是否包含所有工具
#[test]
fn test_tool_list() {
    let output = claw_output(&["tool", "list"]);

    assert!(output.status.success(), "claw tool list should exit with 0");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Available tools"),
        "Tool list should show header"
    );
    // 检查基础工具与当前编译配置的可选工具。
    assert!(stdout.contains("file"), "Tool list should include file");
    assert!(stdout.contains("glob"), "Tool list should include glob");
    assert!(stdout.contains("grep"), "Tool list should include grep");
    assert_eq!(
        stdout.contains("shell"),
        cfg!(feature = "shell-tools"),
        "Tool list should reflect the shell-tools feature"
    );
    assert_eq!(
        stdout.contains("fetch"),
        cfg!(feature = "network-tools"),
        "Tool list should reflect the network-tools feature"
    );
}

/// 测试 memory --help 是否成功
#[test]
fn test_memory_help() {
    let output = claw_output(&["memory", "--help"]);

    assert!(
        output.status.success(),
        "claw memory --help should exit with 0"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Manage memory"),
        "Memory help should show description"
    );
    assert!(
        stdout.contains("store"),
        "Memory help should list store subcommand"
    );
    assert!(
        stdout.contains("search"),
        "Memory help should list search subcommand"
    );
    assert!(
        stdout.contains("list"),
        "Memory help should list list subcommand"
    );
    assert!(
        stdout.contains("clear"),
        "Memory help should list clear subcommand"
    );
}

/// 测试 -V (version) 标志
#[test]
fn test_claw_version() {
    let output = claw_output(&["-V"]);

    assert!(output.status.success(), "claw -V should exit with 0");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "Version should contain package version"
    );
}

/// 测试 tool info 命令对已知工具
#[test]
fn test_tool_info() {
    let tool = if cfg!(feature = "shell-tools") {
        "shell"
    } else {
        "file"
    };
    let output = claw_output(&["tool", "info", tool]);

    assert!(
        output.status.success(),
        "claw tool info {tool} should exit with 0"
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("Tool: {tool}")),
        "Tool info should show tool name"
    );
    assert!(
        stdout.contains("Description:"),
        "Tool info should show description"
    );
}

/// 测试 tool info 对未知工具应输出错误
#[test]
fn test_tool_info_unknown() {
    let output = claw_output(&["tool", "info", "nonexistent_tool"]);

    // 未知工具应返回非零退出码或输出错误信息
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stderr.contains("not found") || stdout.contains("not found"),
        "Unknown tool should show error message"
    );
}

/// A single-shot local HTTP server that answers the Ollama chat protocol.
///
/// The CLI selects Ollama for any model that is neither `claude*` nor `gpt*`,
/// and `OllamaProvider` honours `providers.ollama.base_url`. Pointing the
/// isolated test config at this listener therefore exercises the real
/// `chat` command, the real durable runtime, and the real provider client,
/// without contacting any external service. No new dependency: `std::net`
/// only.
#[cfg(feature = "cloud-providers")]
fn spawn_fake_ollama(reply: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("fake Ollama server should bind");
    let base_url = format!("http://{}", listener.local_addr().expect("bound address"));
    std::thread::spawn(move || {
        // `warmup`/`is_available` probe the root and `/api/tags`.
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            let mut content_length = 0_usize;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:")
                    && let Ok(length) = value.trim().parse::<usize>()
                {
                    content_length = length;
                }
            }
            if content_length > 0 {
                let mut body = vec![0_u8; content_length];
                let _ = reader.read_exact(&mut body);
            }

            let path = request_line.split_whitespace().nth(1).unwrap_or_default();
            let (status, body) = if path.starts_with("/api/chat") {
                (
                    "200 OK",
                    format!(
                        "{{\"message\":{{\"role\":\"assistant\",\"content\":\"{reply}\"}},\"done\":true}}"
                    ),
                )
            } else if path.starts_with("/api/tags") {
                (
                    "200 OK",
                    "{\"models\":[{\"name\":\"fake-model\"}]}".to_string(),
                )
            } else {
                ("200 OK", "{}".to_string())
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    base_url
}

/// Drive one `claw chat` session against a local fake provider.
///
/// Covers the whole CLI chat path the integration suite was missing: start,
/// token rendering, durable terminal state, acknowledgement, and a clean
/// shutdown. The durable run must reach a terminal state before the process
/// exits, which is exactly what the `Cancelling`-as-terminal bug broke.
#[test]
#[cfg(feature = "cloud-providers")]
fn test_claw_chat_renders_a_response_and_settles_the_durable_run() {
    let base_url = spawn_fake_ollama("answer from the fake provider");
    let root = std::env::temp_dir().join(format!(
        "claw-cli-chat-{}-{}",
        std::process::id(),
        NEXT_RUNTIME.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).expect("create isolated CLI runtime directory");

    let mut config = claw_config::Config::default();
    config.workspace.root = root.clone();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("long-term.sqlite3");
    config.agent.model = "fake-model".to_string();
    // Non-streaming keeps the fake provider protocol to one JSON response.
    config.agent.stream = false;
    // `Config::default()` leaves `providers.ollama` unset, and the provider
    // factory refuses a non-`claude*`/`gpt*` model without it.
    config.providers.ollama = Some(claw_config::OllamaProviderConfig {
        api_key: None,
        base_url: Some(base_url),
        model: "fake-model".to_string(),
        enabled: true,
        api_format: "ollama".to_string(),
        display_name: None,
    });
    config
        .save(&root.join("config.toml"))
        .expect("write isolated CLI configuration");

    let mut child = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(&root)
        .args(["chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn claw chat");

    child
        .stdin
        .as_mut()
        .expect("chat stdin is piped")
        .write_all(b"hello\nexit\n")
        .expect("write chat input");
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("claw chat should exit");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "claw chat should exit cleanly\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("answer from the fake provider"),
        "the assistant response must be rendered\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Goodbye!"),
        "the session must exit through the normal shutdown path\nstdout: {stdout}"
    );
    // A completed run must be acknowledged, not left pending. An unacked
    // terminal run would resurface as a startup reconcile prompt next time.
    assert!(
        !stdout.contains("durable CLI run"),
        "a finished chat turn must not leave a run needing startup recovery\nstdout: {stdout}"
    );

    std::fs::remove_dir_all(&root).ok();
}
