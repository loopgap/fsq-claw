//! CLI 集成测试
//!
//! 测试 claw 二进制文件的各个子命令是否正常工作。

use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "cloud-providers")]
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Child, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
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

#[cfg(feature = "cloud-providers")]
struct ChatChild(Child);

#[cfg(feature = "cloud-providers")]
impl Drop for ChatChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
        }
    }
}

#[cfg(feature = "cloud-providers")]
fn capture_chat_output<R: Read + Send + 'static>(
    reader: R,
) -> mpsc::Receiver<std::io::Result<Vec<u8>>> {
    const MAX_OUTPUT: usize = 64 * 1024;
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = reader.take((MAX_OUTPUT + 1) as u64).read_to_end(&mut bytes);
        let result = result.and_then(|_| {
            if bytes.len() > MAX_OUTPUT {
                Err(std::io::Error::other("chat output exceeded 64 KiB"))
            } else {
                Ok(bytes)
            }
        });
        let _ = send.send(result);
    });
    receive
}

#[cfg(feature = "cloud-providers")]
fn bounded_chat_output(child: &mut ChatChild) -> Output {
    let stdout = capture_chat_output(child.0.stdout.take().expect("chat stdout is piped"));
    let stderr = capture_chat_output(child.0.stderr.take().expect("chat stderr is piped"));
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("poll chat child") {
            break status;
        }
        if Instant::now() >= deadline {
            let pid = child.0.id();
            child.0.kill().expect("terminate timed-out chat child");
            let reap_deadline = Instant::now() + Duration::from_secs(5);
            while child.0.try_wait().expect("poll terminated child").is_none() {
                assert!(
                    Instant::now() < reap_deadline,
                    "chat child {pid} did not exit after termination"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("chat child {pid} exceeded the 20-second deadline and was terminated");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout
        .recv_timeout(Duration::from_secs(5))
        .expect("chat stdout did not close")
        .expect("capture bounded chat stdout");
    let stderr = stderr
        .recv_timeout(Duration::from_secs(5))
        .expect("chat stderr did not close")
        .expect("capture bounded chat stderr");
    Output {
        status,
        stdout,
        stderr,
    }
}

#[cfg(feature = "cloud-providers")]
fn run_chat_with_input(input: &[u8]) -> Output {
    let directory = tempfile::Builder::new()
        .prefix("claw-cli-chat-")
        .tempdir()
        .expect("create isolated CLI runtime directory");
    let root = directory.path().to_path_buf();

    let global = claw_config::Config::standard_paths(&root).global;
    assert!(
        !global.try_exists().expect("check global config presence"),
        "chat test requires an isolated global configuration directory"
    );
    if let Some(parent) = global.parent() {
        match std::fs::read_dir(parent) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry.expect("inspect global config backup candidate");
                    assert!(
                        !entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".config.toml.claw-backup-"),
                        "chat test requires no global config backups"
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot verify global config backups: {error}"),
        }
    }

    let base_url = spawn_fake_ollama("answer from the fake provider");
    let mut config = claw_config::Config::default();
    config.workspace.root = root.clone();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("long-term.sqlite3");
    config.agent.model = "fake-model".to_string();
    config.agent.stream = false;
    config.security.allowed_commands.clear();
    config.security.policy_mode = "read_only".to_string();
    config.extensions.skills.clear();
    for provider in [
        &mut config.providers.anthropic,
        &mut config.providers.openai,
        &mut config.providers.google,
        &mut config.providers.azure,
        &mut config.providers.groq,
        &mut config.providers.deepseek,
        &mut config.providers.together,
        &mut config.providers.fireworks,
    ]
    .into_iter()
    .flatten()
    {
        provider.api_key = Some("dummy-local-only".to_string());
        provider.base_url = Some(base_url.clone());
        provider.enabled = false;
    }
    config.providers.custom.clear();
    config.providers.ollama = Some(claw_config::OllamaProviderConfig {
        api_key: Some("dummy-local-only".to_string()),
        base_url: Some(base_url),
        model: "fake-model".to_string(),
        enabled: true,
        api_format: "ollama".to_string(),
        display_name: None,
    });
    config
        .save(&root.join("config.toml"))
        .expect("write isolated CLI configuration");

    let mut child = ChatChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(&root)
            .args(["chat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn claw chat"),
    );
    child
        .0
        .stdin
        .as_mut()
        .expect("chat stdin is piped")
        .write_all(input)
        .expect("write chat input");
    drop(child.0.stdin.take());
    bounded_chat_output(&mut child)
}

/// Drive one `claw chat` session against a local fake provider.
///
/// Checks response rendering, runtime errors, and clean shutdown. The
/// RuntimeServices contract tests cover durable acknowledgement separately.
#[test]
#[cfg(feature = "cloud-providers")]
fn test_claw_chat_renders_a_response_and_settles_the_durable_run() {
    let output = run_chat_with_input(b"hello\nquit\n");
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
        !stderr.contains("[Chat error:"),
        "chat should not report a run or acknowledgement error\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Goodbye!"),
        "the session must exit through the normal shutdown path\nstdout: {stdout}"
    );
    // This checks for a recovery prompt on startup, before the new turn.
    assert!(
        !stdout.contains("durable CLI run"),
        "chat should not start with a pending durable run\nstdout: {stdout}"
    );
}

#[test]
#[cfg(feature = "cloud-providers")]
fn test_claw_chat_exits_cleanly_on_stdin_eof() {
    let output = run_chat_with_input(b"");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "chat should exit on EOF\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stdout.contains("Goodbye!"),
        "EOF should use the normal shutdown path\nstdout: {stdout}"
    );
}
