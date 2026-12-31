//! CLI 集成测试
//!
//! 测试 claw 二进制文件的各个子命令是否正常工作。

use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    io::Read,
    sync::mpsc,
    time::{Duration, Instant},
};
#[cfg(feature = "cloud-providers")]
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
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

#[cfg(target_os = "linux")]
fn probe_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for directory in ["home", "config", "temp", "project"] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
    }
    root
}

#[cfg(target_os = "linux")]
fn probe_tree(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    fn visit(
        root: &std::path::Path,
        directory: &std::path::Path,
        files: &mut std::collections::BTreeMap<std::path::PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let is_directory = path.is_dir();
            files.insert(
                path.strip_prefix(root).unwrap().to_path_buf(),
                if is_directory {
                    None
                } else {
                    Some(std::fs::read(&path).unwrap())
                },
            );
            if is_directory {
                visit(root, &path, files);
            }
        }
    }
    let mut files = std::collections::BTreeMap::new();
    visit(root, root, &mut files);
    files
}

#[cfg(target_os = "linux")]
fn probe_output(
    root: &std::path::Path,
    cwd: &std::path::Path,
    args: &[&str],
    environment: &[(&str, &std::path::Path)],
) -> Output {
    let before = probe_tree(root);
    let mut command = Command::new(env!("CARGO_BIN_EXE_claw"));
    command
        .current_dir(cwd)
        .env("HOME", root.join("home"))
        .env("USERPROFILE", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("APPDATA", root.join("config"))
        .env("LOCALAPPDATA", root.join("config"))
        .env("TMPDIR", root.join("temp"))
        .env("TEMP", root.join("temp"))
        .env("TMP", root.join("temp"))
        .env("RUST_LOG", "warn");
    for name in [
        "CLAW_DATA_ROOT",
        "CLAW_MEMORY_DB",
        "CLAW_GRAPH_DB",
        "CLAW_PROBE_MAX_DB_BYTES",
        "CLAW_PROBE_WAL_PER_DB_SOFT_BYTES",
        "CLAW_PROBE_MAX_WAL_BYTES",
        "CLAW_PROBE_WAL_COMBINED_SOFT_BYTES",
        "CLAW_PROBE_WAL_COMBINED_HARD_BYTES",
        "CLAW_PROBE_LEDGER_MAX_RESERVED_BYTES",
    ] {
        command.env_remove(name);
    }
    for (name, path) in environment {
        command.env(name, path);
    }
    let mut child = CliChild(
        command
            .args(["probe", "--json"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = bounded_cli_output(&mut child);
    assert_eq!(
        probe_tree(root),
        before,
        "probe changed files or directories"
    );
    output
}

#[cfg(target_os = "linux")]
fn probe_layout(memory_db: &std::path::Path, graph_root: &std::path::Path, sizes: (usize, usize)) {
    std::fs::create_dir_all(memory_db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(graph_root).unwrap();
    std::fs::write(memory_db, vec![b'm'; sizes.0]).unwrap();
    std::fs::write(graph_root.join("graph-checkpoints.db"), vec![b'g'; sizes.1]).unwrap();
    std::fs::write(
        graph_root.join(".claw-storage-ledger.json"),
        r#"{"version":3,"reservations":{},"request_tails":{},"pending_main_growth":{}}"#,
    )
    .unwrap();
}

#[cfg(target_os = "linux")]
fn assert_probe_sizes(output: &Output, sizes: (usize, usize)) {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let results: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["probe"], "storage_ledger");
    assert_eq!(results[1]["probe"], "wal_db_sizes");
    for result in &results {
        assert_eq!(result.as_object().unwrap().len(), 4);
        assert_eq!(result["status"], "pass");
    }
    let value = results[1]["value"].as_str().unwrap();
    assert!(
        value.contains(&format!(" memory.db={}B", sizes.0)),
        "{value}"
    );
    assert!(
        value.contains(&format!(" graph-checkpoints.db={}B", sizes.1)),
        "{value}"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn probe_uses_default_runtime_storage_layout_read_only() {
    let root = probe_fixture();
    let cwd = root.path().join("project");
    probe_layout(&cwd.join("memory.db"), &cwd.join("memory"), (11, 17));
    std::fs::write(cwd.join("memory/memory.db"), [b'x'; 31]).unwrap();
    assert_probe_sizes(&probe_output(root.path(), &cwd, &[], &[]), (11, 17));
    assert_probe_sizes(
        &probe_output(
            root.path(),
            &cwd,
            &[],
            &[("CLAW_DATA_ROOT", std::path::Path::new(""))],
        ),
        (11, 17),
    );
}

#[test]
#[cfg(target_os = "linux")]
fn probe_uses_layered_absolute_storage_paths_read_only() {
    let root = probe_fixture();
    let cwd = root.path().join("project");
    let shared = root.path().join("shared-data");
    let memory_db = shared.join("long-term.sqlite3");
    probe_layout(&memory_db, &shared, (19, 23));
    std::fs::create_dir_all(root.path().join("config/claw")).unwrap();
    std::fs::write(
        root.path().join("config/claw/config.toml"),
        format!("[memory]\npath = {memory_db:?}\n"),
    )
    .unwrap();
    std::fs::create_dir_all(cwd.join(".claw")).unwrap();
    std::fs::write(
        cwd.join(".claw/config.toml"),
        format!("[workspace]\nmemory_dir = {shared:?}\n"),
    )
    .unwrap();
    assert_probe_sizes(&probe_output(root.path(), &cwd, &[], &[]), (19, 23));
    let overrides = root.path().join("overrides");
    let override_memory = overrides.join("memory.db");
    probe_layout(&override_memory, &overrides, (53, 59));
    std::fs::remove_file(overrides.join(".claw-storage-ledger.json")).unwrap();
    let override_graph = overrides.join("graph-checkpoints.db");
    assert_probe_sizes(
        &probe_output(
            root.path(),
            &cwd,
            &[],
            &[
                ("CLAW_MEMORY_DB", &override_memory),
                ("CLAW_GRAPH_DB", &override_graph),
            ],
        ),
        (53, 59),
    );
}

#[test]
#[cfg(target_os = "linux")]
fn probe_preserves_explicit_roots_and_database_overrides_read_only() {
    let root = probe_fixture();
    let cwd = root.path().join("project");
    std::fs::write(cwd.join("config.toml"), "[broken").unwrap();
    let environment_root = root.path().join("environment-root");
    let cli_root = root.path().join("cli-root");
    let override_root = root.path().join("database-overrides");
    probe_layout(
        &environment_root.join("memory.db"),
        &environment_root,
        (29, 31),
    );
    probe_layout(&cli_root.join("memory.db"), &cli_root, (37, 41));
    let memory_db = override_root.join("memory.db");
    probe_layout(&memory_db, &override_root, (43, 47));
    std::fs::remove_file(override_root.join(".claw-storage-ledger.json")).unwrap();
    let graph_db = override_root.join("graph-checkpoints.db");
    let environment = [("CLAW_DATA_ROOT", environment_root.as_path())];
    assert_probe_sizes(
        &probe_output(root.path(), &cwd, &[], &environment),
        (29, 31),
    );
    let args = ["--data-root", cli_root.to_str().unwrap()];
    assert_probe_sizes(
        &probe_output(root.path(), &cwd, &args, &environment),
        (37, 41),
    );
    for (overrides, sizes) in [
        (vec![("CLAW_MEMORY_DB", memory_db.as_path())], (43, 41)),
        (vec![("CLAW_GRAPH_DB", graph_db.as_path())], (37, 47)),
        (
            vec![
                ("CLAW_MEMORY_DB", memory_db.as_path()),
                ("CLAW_GRAPH_DB", graph_db.as_path()),
            ],
            (43, 47),
        ),
    ] {
        assert_probe_sizes(&probe_output(root.path(), &cwd, &args, &overrides), sizes);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn probe_reports_missing_configured_storage_and_rejects_bad_config_read_only() {
    let root = probe_fixture();
    let cwd = root.path().join("project");
    let config_path = cwd.join("config.toml");
    std::fs::write(
        &config_path,
        "[memory]\npath = 'absent-memory.db'\n[workspace]\nmemory_dir = 'absent-graph'\n",
    )
    .unwrap();
    let output = probe_output(root.path(), &cwd, &["--only", "wal_db_sizes"], &[]);
    assert_eq!(output.status.code(), Some(2));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], "unavailable");
    let value = result["value"].as_str().unwrap();
    assert!(value.contains("absent-memory.db"), "{value}");
    assert!(value.contains("absent-graph"), "{value}");
    probe_layout(
        &cwd.join("absent-memory.db"),
        &cwd.join("absent-graph"),
        (61, 67),
    );
    assert_probe_sizes(&probe_output(root.path(), &cwd, &[], &[]), (61, 67));
    std::fs::write(&config_path, "[broken").unwrap();
    let output = probe_output(root.path(), &cwd, &["--only", "wal_db_sizes"], &[]);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("config.toml"));
}

#[test]
#[cfg(target_os = "linux")]
fn probe_uses_verified_config_preimage_with_clean_ndjson_read_only() {
    let root = probe_fixture();
    let cwd = root.path().join("project");
    let graph_root = root.path().join("recovered-data");
    let mut config = claw_config::Config::default();
    config.memory.path = graph_root.join("long-term.sqlite3");
    config.workspace.memory_dir = graph_root.clone();
    probe_layout(&config.memory.path, &graph_root, (71, 73));
    let config_path = cwd.join("config.toml");
    config.save(&config_path).unwrap();
    config.save(&config_path).unwrap();
    std::fs::write(&config_path, "[broken").unwrap();
    let output = probe_output(root.path(), &cwd, &[], &[]);
    assert_probe_sizes(&output, (71, 73));
    assert!(String::from_utf8_lossy(&output.stderr).contains("using verified preimage"));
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

#[test]
#[cfg(unix)]
fn memory_list_displays_stored_entries_without_changing_empty_search() {
    let root = tempfile::tempdir().unwrap();
    for directory in ["home", "config", "temp"] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
    }
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.managed_roots = vec![root.path().to_path_buf()];
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.temp_dir = root.path().join("temp");
    config.memory.path = root.path().join("memory.db");
    config.save(&root.path().join("config.toml")).unwrap();

    let invoke = |args: &[&str]| {
        let before = matches!(
            args,
            ["memory", "list"] | ["memory", "search", ..] | ["tool", ..]
        )
        .then(|| d14_tree(root.path()));
        let output = isolated_cli_output(root.path(), args);
        if let Some(before) = before {
            assert_d14_unchanged(root.path(), &before, args);
        }
        assert!(
            output.status.success(),
            "{args:?} failed\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let mut stored = Vec::new();
    for (content, tags) in [
        ("first memory listing sentinel α", "first-tag,中文"),
        ("second memory listing sentinel beta", "second-tag"),
    ] {
        let output = invoke(&[
            "memory",
            "store",
            "--content",
            content,
            "--tags",
            tags,
            "--allow-maintenance-write",
        ]);
        let id = output
            .lines()
            .find_map(|line| line.strip_prefix("Stored memory with ID: "))
            .expect("store prints its persisted entry ID");
        assert!(!id.is_empty());
        stored.push((content, tags.replace(',', ", "), id.to_owned()));
    }

    let listing = invoke(&["memory", "list"]);
    assert!(listing.contains("Total memories: 2"), "{listing}");
    for (content, tags, id) in &stored {
        assert!(listing.contains(*content), "{listing}");
        assert!(listing.contains(&format!("ID: {id}")), "{listing}");
        assert!(listing.contains(&format!("Tags: {tags}")), "{listing}");
    }

    let search = invoke(&["memory", "search", "--query", ""]);
    assert_eq!(search.trim(), "No memories found.");
    let search = invoke(&["memory", "search", "--query", "beta", "--limit", "1"]);
    assert!(search.contains("Found 1 result(s):"), "{search}");
    assert!(search.contains(&stored[1].2), "{search}");
    assert!(!search.contains(&stored[0].2), "{search}");
    assert!(invoke(&["tool", "list"]).contains("Available tools:"));
    assert!(invoke(&["tool", "info", "file"]).contains("Tool: file"));

    assert!(invoke(&["memory", "clear"]).contains("All memories cleared."));
    let listing = invoke(&["memory", "list"]);
    assert!(listing.contains("Total memories: 0"), "{listing}");
    assert!(!listing.contains("ID:"), "{listing}");
    let search = invoke(&["memory", "search", "--query", "sentinel"]);
    assert_eq!(search.trim(), "No memories found.");
}

/// Isolated CLI runtime with a writable memory database for admission/bypass tests.
fn isolated_memory_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for directory in ["home", "config", "temp"] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
    }
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.temp_dir = root.path().join("temp");
    config.memory.path = root.path().join("memory.db");
    config.save(&root.path().join("config.toml")).unwrap();
    root
}

#[test]
fn memory_store_is_rejected_without_maintenance_flag() {
    let root = isolated_memory_root();
    let output = isolated_cli_output(
        root.path(),
        &[
            "memory",
            "store",
            "--content",
            "bypassed",
            "--tags",
            "probe",
        ],
    );
    assert!(
        !output.status.success(),
        "store without the bypass flag must fail"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("maintenance bypass"), "{stderr}");
}

#[test]
fn memory_store_needs_flag_and_clear_runs_through_facade() {
    let root = isolated_memory_root();

    let denied = isolated_cli_output(
        root.path(),
        &["memory", "store", "--content", "one", "--tags", "t1"],
    );
    assert!(!denied.status.success());

    let stored = isolated_cli_output(
        root.path(),
        &[
            "memory",
            "store",
            "--content",
            "facade-bypass-probe",
            "--tags",
            "probe",
            "--allow-maintenance-write",
        ],
    );
    assert!(
        stored.status.success(),
        "store with the bypass flag must succeed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&stored.stdout),
        String::from_utf8_lossy(&stored.stderr)
    );

    let listing = isolated_cli_output(root.path(), &["memory", "list"]);
    let listing_text = String::from_utf8_lossy(&listing.stdout);
    assert!(listing_text.contains("Total memories: 1"), "{listing_text}");
    assert!(
        listing_text.contains("facade-bypass-probe"),
        "{listing_text}"
    );

    let cleared = isolated_cli_output(root.path(), &["memory", "clear"]);
    assert!(cleared.status.success());
    let cleared_text = String::from_utf8_lossy(&cleared.stdout);
    assert!(cleared_text.contains("All memories cleared."));

    let listing = isolated_cli_output(root.path(), &["memory", "list"]);
    assert!(String::from_utf8_lossy(&listing.stdout).contains("Total memories: 0"));
}

#[test]
fn tool_test_unknown_tool_fails_closed() {
    let root = isolated_memory_root();
    let output = isolated_cli_output(root.path(), &["tool", "test", "no_such_tool_xyz"]);
    assert!(!output.status.success(), "unknown tool must fail closed");
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        out.contains("not found") || err.contains("not found"),
        "{out}{err}"
    );
}

#[test]
fn tool_test_read_only_probe_runs_through_facade() {
    let root = isolated_memory_root();
    std::fs::write(root.path().join("sentinel.txt"), "probe").unwrap();
    let args = serde_json::json!({"pattern": "sentinel.txt", "path": "."}).to_string();
    let output = isolated_cli_output(root.path(), &["tool", "test", "glob", "--args", &args]);
    assert!(
        output.status.success(),
        "read-only probe must be admitted through the facade\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Result:"), "{stdout}");
    assert!(stdout.contains("sentinel.txt"), "{stdout}");
}

#[cfg(feature = "shell-tools")]
#[test]
fn tool_test_declined_side_effect_tool_does_not_execute() {
    use std::io::Write as _;
    let root = isolated_memory_root();
    let args = serde_json::json!({"command": "echo confirmation-probe"}).to_string();
    let mut child = CliChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(root.path())
            .args(["tool", "test", "shell", "--args", &args])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    {
        let mut stdin = child.0.stdin.take().expect("stdin is piped");
        stdin.write_all(b"n\n").unwrap();
        stdin.flush().unwrap();
    }
    let output = bounded_cli_output(&mut child);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "declined run should resolve as aborted\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("Aborted."), "{stdout}");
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

fn isolated_tool_output(args: &[&str]) -> (Output, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    for directory in ["home", "config", "temp"] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
    }
    let mut config = claw_config::Config::default();
    config.workspace.root = root.path().to_path_buf();
    config.workspace.managed_roots = vec![root.path().to_path_buf()];
    config.workspace.memory_dir = root.path().join("runtime");
    config.workspace.logs_dir = root.path().join("logs");
    config.workspace.temp_dir = root.path().join("temp");
    config.memory.path = root.path().join("memory.db");
    config.save(&root.path().join("config.toml")).unwrap();

    (isolated_cli_output(root.path(), args), root)
}

fn isolated_cli_output(root: &std::path::Path, args: &[&str]) -> Output {
    let mut child = CliChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(root)
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("APPDATA", root.join("config"))
            .env("LOCALAPPDATA", root.join("config"))
            .env("TMPDIR", root.join("temp"))
            .env("TEMP", root.join("temp"))
            .env("TMP", root.join("temp"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    bounded_cli_output(&mut child)
}

#[derive(Debug, PartialEq, Eq)]
struct D14File {
    bytes: Option<Vec<u8>>,
    modified: std::time::SystemTime,
    readonly: bool,
    #[cfg(unix)]
    mode: u32,
}

// Include directories and mtimes: identical database bytes alone miss backup/log writes.
fn d14_tree(root: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, D14File> {
    fn visit(
        root: &std::path::Path,
        path: &std::path::Path,
        files: &mut std::collections::BTreeMap<std::path::PathBuf, D14File>,
    ) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        assert!(
            !metadata.is_symlink(),
            "unexpected fixture link: {}",
            path.display()
        );
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        files.insert(
            path.strip_prefix(root).unwrap().to_path_buf(),
            D14File {
                bytes: metadata.is_file().then(|| std::fs::read(path).unwrap()),
                modified: metadata.modified().unwrap(),
                readonly: metadata.permissions().readonly(),
                #[cfg(unix)]
                mode: metadata.permissions().mode(),
            },
        );
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), files);
            }
        }
    }
    let mut files = std::collections::BTreeMap::new();
    visit(root, root, &mut files);
    files
}

fn assert_d14_unchanged(
    root: &std::path::Path,
    before: &std::collections::BTreeMap<std::path::PathBuf, D14File>,
    args: &[&str],
) {
    let after = d14_tree(root);
    for path in before.keys().chain(after.keys()) {
        assert!(
            before.get(path) == after.get(path),
            "{args:?} changed {} (path, bytes, mtime or permissions)",
            path.display()
        );
    }
}

#[test]
fn d14_tool_queries_do_not_initialize_storage() {
    for (args, success, text) in [
        (vec!["tool", "list"], true, "Available tools:"),
        (vec!["tool", "info", "file"], true, "Tool: file"),
        (
            vec!["tool", "info", "nonexistent_tool"],
            false,
            "Tool 'nonexistent_tool' not found",
        ),
    ] {
        let (_, root) = isolated_tool_output(&["--version"]);
        let before = d14_tree(root.path());
        let output = isolated_cli_output(root.path(), &args);
        assert_d14_unchanged(root.path(), &before, &args);
        assert_eq!(output.status.success(), success, "{output:?}");
        let bytes = if success {
            output.stdout
        } else {
            output.stderr
        };
        assert!(String::from_utf8_lossy(&bytes).contains(text), "{bytes:?}");
    }
}

#[test]
fn d14_missing_memory_queries_fail_without_initializing_storage() {
    for args in [
        vec!["memory", "list"],
        vec!["memory", "search", "--query", "sentinel"],
    ] {
        let (_, root) = isolated_tool_output(&["--version"]);
        let before = d14_tree(root.path());
        let output = isolated_cli_output(root.path(), &args);
        assert_d14_unchanged(root.path(), &before, &args);
        assert!(
            !output.status.success(),
            "missing store must fail: {output:?}"
        );
        assert!(!output.stderr.is_empty(), "missing store must be explicit");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Total memories: 0"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("No memories found."));
    }
}

/// 测试 tool info 对未知工具应输出错误并返回失败。
#[test]
fn test_tool_info_unknown() {
    let (output, _root) = isolated_tool_output(&["tool", "info", "nonexistent_tool"]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("Tool 'nonexistent_tool' not found"),
        "{stderr}"
    );
    assert!(stderr.contains("Available tools:"), "{stderr}");
    assert!(!stdout.contains("Result:"), "{stdout}");
}

#[test]
fn test_tool_test_unknown_exits_unsuccessfully() {
    let (output, _root) = isolated_tool_output(&["tool", "test", "nonexistent_tool"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("Tool 'nonexistent_tool' not found"),
        "{stderr}"
    );
    assert!(stderr.contains("Available tools:"), "{stderr}");
    assert!(!stdout.contains("Result:"), "{stdout}");
}

#[test]
fn test_tool_test_execution_failure_exits_unsuccessfully() {
    let (output, root) = isolated_tool_output(&[
        "tool",
        "test",
        "file",
        "--args",
        r#"{"action":"read","path":"u11-missing-file.txt"}"#,
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stderr.contains("Tool 'file' failed:"), "{stderr}");
    assert!(
        stderr.contains("Access denied while opening 'u11-missing-file.txt'"),
        "{stderr}"
    );
    assert!(!stdout.contains("Result:"), "{stdout}");

    let pairs: Vec<_> = std::fs::read_dir(root.path().join("runtime/backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                name.starts_with("state-pair-") && name.ends_with(".pair.json")
            })
        })
        .collect();
    // A direct error return would skip the second, shutdown-published pair.
    assert_eq!(pairs.len(), 2, "startup and shutdown must publish a pair");
    for path in pairs {
        let pair: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(pair["schema_version"], 2);
        for field in ["memory_manifest", "graph_manifest"] {
            let manifest = std::path::Path::new(pair[field].as_str().unwrap());
            assert!(manifest.is_file(), "{}", manifest.display());
        }
    }
}

#[test]
fn test_tool_test_read_succeeds() {
    let (output, root) = isolated_tool_output(&[
        "tool",
        "test",
        "file",
        "--args",
        r#"{"action":"read","path":"config.toml"}"#,
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("Result:\n"), "{stdout}");
    let expected = std::fs::read_to_string(root.path().join("config.toml")).unwrap();
    assert!(stdout.contains(expected.trim_end()), "{stdout}");
}

fn configure_skill_runtime(root: &std::path::Path, skill_dir: std::path::PathBuf) {
    let mut config = claw_config::Config::default();
    config.workspace.root = root.into();
    config.workspace.managed_roots = vec![root.into()];
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.db");
    config.security.allowed_paths = vec![root.into()];
    config
        .extensions
        .skills
        .push(claw_config::SkillSourceConfig {
            path: skill_dir,
            required: true,
            timeout_ms: None,
        });
    config.save(&root.join("config.toml")).unwrap();
}

#[cfg(all(unix, feature = "headless"))]
#[test]
fn skill_preview_cli_uses_the_existing_private_host_without_starting_a_run() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("runtime.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (stream, _) = loop {
            match listener.accept() {
                Ok(stream) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("preview peer did not connect: {error}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: claw_api::host::HostRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(request.op, claw_api::host::HostOperation::SkillPreview);
        assert_eq!(request.principal, "operator");
        assert!(request.run_id.is_empty());
        let preview: claw_api::host::HostSkillPreview =
            serde_json::from_value(request.body).unwrap();
        assert_eq!(preview.invocations[0].skill, "inspect");
        assert_eq!(
            preview.invocations[0].arguments,
            serde_json::json!({"path":"saved.txt"})
        );
        reader.get_mut().write_all(b"{\"type\":\"result\",\"data\":{\"plan_fingerprint\":\"saved-plan\",\"invocations\":[]}}\n").unwrap();
    });
    let mut child = CliChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .args([
                "skill",
                "preview",
                "inspect",
                "--args",
                r#"{"path":"saved.txt"}"#,
                "--socket",
                socket.to_str().unwrap(),
                "--principal",
                "operator",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let output = bounded_cli_output(&mut child);
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("saved-plan"));
    assert!(!directory.path().join("runtime").exists());
}

#[test]
fn explicit_skill_cli_runs_without_a_model_and_replays_the_original_request() {
    let root = tempfile::tempdir().unwrap();
    let skill_dir = root.path().join("skills/inspect");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let observed = root.path().join("observation.txt");
    std::fs::write(&observed, "recorded observation").unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "---\nname: inspect\ndescription: Read an observation\nallowed_tools: [file]\ninput_schema:\n  type: object\n  properties:\n    path:\n      type: string\n  required: [path]\n  additionalProperties: false\nexecution:\n  steps:\n    - action: file\n      args:\n        action: {from: literal, value: read}\n        path: {from: input, name: path}\n---\nRead the supplied observation.\n").unwrap();
    configure_skill_runtime(root.path(), skill_dir);
    let invoke = |args: &str| {
        let mut child = CliChild(
            Command::new(env!("CARGO_BIN_EXE_claw"))
                .current_dir(root.path())
                .args([
                    "skill",
                    "run",
                    "inspect",
                    "--args",
                    args,
                    "--request-id",
                    "explicit-cli-request",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        bounded_cli_output(&mut child)
    };
    let args = serde_json::json!({"path":observed}).to_string();
    let output = invoke(&args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("recorded observation"));
    std::fs::write(&observed, "changed after commit").unwrap();
    let replay = invoke(&args);
    assert!(
        replay.status.success(),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );
    let replay = String::from_utf8_lossy(&replay.stdout);
    assert!(replay.contains("\"state\":\"completed\""));
    assert!(replay.contains("\"reexecuted\":false"));
    assert!(replay.contains("\"response\":null"));
    assert!(
        !replay.contains("changed after commit"),
        "replay performed fresh I/O"
    );
    let changed =
        invoke(&serde_json::json!({"path":root.path().join("different.txt")}).to_string());
    assert!(!changed.status.success());
    assert!(String::from_utf8_lossy(&changed.stderr).contains("idempotency key collision"));
}

#[test]
fn interrupted_explicit_skill_resumes_the_original_plan_after_template_update() {
    let root = tempfile::tempdir().unwrap();
    let skill_dir = root.path().join("skills/inspect");
    std::fs::create_dir_all(&skill_dir).unwrap();
    let skill = "---\nname: inspect\ndescription: Read a recorded observation\nallowed_tools: [file]\nrequire_confirmation: true\ninput_schema:\n  type: object\n  properties:\n    path:\n      type: string\n  required: [path]\n  additionalProperties: false\nexecution:\n  steps:\n    - action: file\n      args:\n        action: {from: literal, value: read}\n        path: {from: input, name: path}\n---\nRun the fixed read.\n";
    std::fs::write(skill_dir.join("SKILL.md"), skill).unwrap();
    configure_skill_runtime(root.path(), skill_dir.clone());
    let destination = root.path().join("result.txt");
    std::fs::write(&destination, "original-plan").unwrap();
    let args = serde_json::json!({"path":destination}).to_string();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_claw"));
        command.current_dir(root.path()).args([
            "skill",
            "run",
            "inspect",
            "--args",
            &args,
            "--request-id",
            "interrupted-skill",
        ]);
        command
    };
    let log_path = root.path().join("waiting.log");
    let error_path = root.path().join("waiting-error.log");
    let mut original = CliChild(
        command()
            .stdin(Stdio::piped())
            .stdout(std::fs::File::create(&log_path).unwrap())
            .stderr(std::fs::File::create(&error_path).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let output = std::fs::read_to_string(&log_path).unwrap();
        assert!(output.len() <= 64 * 1024);
        if output.contains("[y/N]") {
            break;
        }
        assert!(
            original.0.try_wait().unwrap().is_none(),
            "{}",
            std::fs::read_to_string(&error_path).unwrap()
        );
        assert!(
            Instant::now() < deadline,
            "original request never reached durable confirmation"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "original-plan"
    );
    original.0.kill().unwrap();
    original.0.wait().unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        skill
            .replace("type: string", "type: integer")
            .replace("value: read", "value: write"),
    )
    .unwrap();
    let mut resumed = CliChild(
        command()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    std::io::Write::write_all(&mut resumed.0.stdin.take().unwrap(), b"y\ny\n").unwrap();
    let output = bounded_cli_output(&mut resumed);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&destination).unwrap(),
        "original-plan"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("original-plan"));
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

struct CliChild(Child);

impl Drop for CliChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn capture_cli_output<R: Read + Send + 'static>(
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

fn bounded_cli_output(child: &mut CliChild) -> Output {
    let stdout = capture_cli_output(child.0.stdout.take().expect("chat stdout is piped"));
    let stderr = capture_cli_output(child.0.stderr.take().expect("chat stderr is piped"));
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

    let mut child = CliChild(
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
    bounded_cli_output(&mut child)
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

#[cfg(all(unix, feature = "headless"))]
fn read_headless_runtime(
    root: &std::path::Path,
    socket: &std::path::Path,
) -> (CliChild, claw_api::host::HostFrame<serde_json::Value>) {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let startup_deadline = Instant::now() + Duration::from_secs(5);
    let mut child = CliChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(root)
            .env("FSQ_RESOURCE_PROFILE", "diagnostic")
            .args([
                "serve",
                "--socket",
                socket.to_str().unwrap(),
                "--principal",
                "operator",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = capture_cli_output(child.0.stdout.take().unwrap());
    let stderr = capture_cli_output(child.0.stderr.take().unwrap());
    let request_runtime = |mut stream: UnixStream,
                           deadline: Instant|
     -> std::io::Result<claw_api::host::HostFrame<serde_json::Value>> {
        let remaining = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|duration| !duration.is_zero())
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "runtime deadline")
                })
        };
        stream.set_write_timeout(Some(remaining()?))?;
        serde_json::to_writer(
            &mut stream,
            &claw_api::host::HostRequest {
                version: claw_api::host::HOST_PROTOCOL_VERSION,
                principal: "operator".into(),
                op: claw_api::host::HostOperation::Runtime,
                run_id: String::new(),
                body: serde_json::Value::Null,
            },
        )
        .map_err(std::io::Error::other)?;
        stream.write_all(b"\n")?;
        stream.set_read_timeout(Some(remaining()?))?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        serde_json::from_str(&line).map_err(std::io::Error::other)
    };
    let result = (|| -> std::io::Result<_> {
        let stream = loop {
            match UnixStream::connect(socket) {
                Ok(stream) => break stream,
                Err(_) if Instant::now() < startup_deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error),
            }
        };
        // Binding precedes initialization; only a real response establishes readiness.
        let ready = request_runtime(stream, startup_deadline)?;
        if ready.kind != claw_api::host::HostFrameKind::Result {
            return Err(std::io::Error::other(format!(
                "headless readiness returned {:?}: {}",
                ready.kind, ready.data
            )));
        }
        let request_deadline = Instant::now() + Duration::from_secs(3);
        request_runtime(UnixStream::connect(socket)?, request_deadline)
    })();
    match result {
        Ok(frame) => (child, frame),
        Err(error) => {
            let _ = child.0.kill();
            let deadline = Instant::now() + Duration::from_secs(5);
            while matches!(child.0.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let output = |receive: mpsc::Receiver<std::io::Result<Vec<u8>>>| {
                receive
                    .recv_timeout(Duration::from_secs(5))
                    .map(|result| result.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
            };
            let stdout = output(stdout);
            let stderr = output(stderr);
            panic!(
                "headless runtime request failed: {error}\nstdout: {stdout:?}\nstderr: {stderr:?}"
            );
        }
    }
}

#[cfg(all(unix, feature = "headless"))]
fn readiness_runtime_config(root: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.into();
    config.workspace.managed_roots = vec![root.into()];
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.db");
    config.agent.max_concurrent_runs = 2;
    config.agent.context_window = 8192;
    config.agent.max_tokens = 4096;
    config.runtime.resources.active_tasks = 2;
    config.runtime.resources.waiting_tasks = 3;
    config.save(&root.join("config.toml")).unwrap();
}

#[cfg(all(unix, feature = "headless"))]
#[test]
fn runtime_reply_reports_effective_diagnostic_limits() {
    let root = tempfile::tempdir().unwrap();
    readiness_runtime_config(root.path());
    let socket = root.path().join("runtime.sock");
    let (mut child, frame) = read_headless_runtime(root.path(), &socket);
    assert_eq!(frame.kind, claw_api::host::HostFrameKind::Result);
    let reply = frame.data;
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert_eq!(reply["configuration"]["agent"]["max_concurrent_runs"], 2);
    assert_eq!(reply["resource_usage"]["available_active"], 1);
    assert_eq!(reply["resource_usage"]["available_waiting"], 0);
    assert_eq!(reply["resource_usage_mode"], "diagnostic");
    // Headless serving without a microduck socket runs the EmbeddedAgent profile, whose
    // ordinary-run ceiling is 1 regardless of the configured max_concurrent_runs.
    assert_eq!(reply["admission"]["ordinary"]["available_active"], 1);
    assert_eq!(reply["admission"]["ordinary"]["available_waiting"], 3);
    assert_eq!(reply["admission"]["diagnostic"], reply["resource_usage"]);
}

#[cfg(all(unix, feature = "headless"))]
#[test]
fn runtime_reply_reports_bound_model_budget_without_blocking_offline_startup() {
    let root = tempfile::tempdir().unwrap();
    readiness_runtime_config(root.path());
    let socket = root.path().join("runtime.sock");
    let (mut child, frame) = read_headless_runtime(root.path(), &socket);
    assert_eq!(frame.kind, claw_api::host::HostFrameKind::Result);
    let reply = frame.data;
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert_eq!(reply["configuration"]["agent"]["context_window"], 8192);
    assert_eq!(reply["configuration"]["agent"]["max_tokens"], 4096);
    assert_eq!(reply["model_context"]["context_window"], 4096);
    assert_eq!(reply["model_context"]["output_reserve"], 2048);
    assert_eq!(reply["resource_status"]["online_allowed"], false);

    let invalid_root = tempfile::tempdir().unwrap();
    readiness_runtime_config(invalid_root.path());
    let config_path = invalid_root.path().join("config.toml");
    let mut config = claw_config::Config::load(&config_path).unwrap();
    config.agent.system_prompt = Some("budget input ".repeat(4096));
    config.save(&config_path).unwrap();
    let model_socket = invalid_root.path().join("model.sock");
    let model = std::os::unix::net::UnixListener::bind(&model_socket).unwrap();
    model.set_nonblocking(true).unwrap();
    let invalid_socket = invalid_root.path().join("runtime.sock");
    let mut invalid = CliChild(
        Command::new(env!("CARGO_BIN_EXE_claw"))
            .current_dir(invalid_root.path())
            .env("FSQ_RESOURCE_PROFILE", "full")
            .args([
                "serve",
                "--socket",
                invalid_socket.to_str().unwrap(),
                "--principal",
                "operator",
                "--model-socket",
                model_socket.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = invalid.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "invalid online model started serving"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(!status.success());
    let mut error = String::new();
    use std::io::Read;
    invalid
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(
        error.contains("Model has no conversation input capacity"),
        "{error}"
    );
    assert!(matches!(model.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    assert!(
        !invalid_socket.exists(),
        "rejected startup retained its socket"
    );
}
