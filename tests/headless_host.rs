#![cfg(all(target_os = "linux", feature = "headless"))]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(host: &mut Command, socket: &Path) -> Server {
    let child = host
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the headless Claw executable");
    wait_for_server(child, socket)
}

fn wait_for_server(child: Child, socket: &Path) -> Server {
    let mut server = Server(child);
    let deadline = Instant::now() + TEST_TIMEOUT;
    let control = claw_api::host::control_socket_path(socket).expect("control socket path");
    while ![socket, control.as_path()].iter().all(|path| {
        std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == 0o600)
    }) {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "headless host exited during startup"
        );
        assert!(
            Instant::now() < deadline,
            "headless socket failed to appear"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    server
}

fn connect(socket: &Path, request: &Value) -> BufReader<UnixStream> {
    let mut stream = UnixStream::connect(socket).expect("connect headless socket");
    stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
    writeln!(stream, "{request}").expect("write headless request");
    BufReader::new(stream)
}

fn frame(stream: &mut BufReader<UnixStream>) -> Value {
    let mut line = String::new();
    assert!(stream.read_line(&mut line).expect("read headless frame") > 0);
    serde_json::from_str(&line).expect("valid headless frame")
}

fn request(op: &str, run_id: &str, body: Value) -> Value {
    json!({"version":1,"principal":"operator","op":op,"run_id":run_id,"body":body})
}

fn rpc(socket: &Path, request: Value) -> Value {
    frame(&mut connect(socket, &request))
}

#[test]
fn pending_recovery_exposes_only_static_diagnostics_without_opening_databases() {
    let temp = tempfile::tempdir().expect("create isolated diagnostic root");
    let root = temp.path();
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.join("claw.sock");
    let control = claw_api::host::control_socket_path(&socket).unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.sqlite");
    std::fs::create_dir_all(root.join("runtime/backups")).unwrap();
    std::fs::write(
        root.join("runtime/backups/recovery-required-test.json"),
        b"{}",
    )
    .unwrap();
    config.save(&root.join("config.toml")).unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(root)
        .args(["serve", "--principal", "operator", "--socket"])
        .arg(&socket)
        .env("FSQ_RESOURCE_PROFILE", "diagnostic")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let _server = wait_for_server(child, &socket);
    for path in [&socket, &control] {
        let runtime = rpc(path, request("runtime", "", Value::Null));
        assert_eq!(runtime["type"], "result", "{runtime}");
        assert_eq!(runtime["data"]["mode"], "storage_recovery");
        assert_eq!(runtime["data"]["reconciliation_required"], true);
        assert_eq!(
            runtime["data"]["storage_diagnostic"]["reconciliation_required"],
            true
        );
        assert!(
            !runtime["data"]["storage_diagnostic"]["errors"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(runtime["data"].get("snapshot_fingerprint").is_none());
        assert!(runtime["data"].get("thread_id").is_none());
        assert!(runtime["data"].get("microduck").is_none());
    }
    let requested = rpc(
        &control,
        request("runtime", "", json!({"include_storage": true})),
    );
    assert_eq!(requested["type"], "result", "{requested}");
    assert_eq!(requested["data"]["mode"], "storage_recovery");
    assert!(requested["data"].get("storage_status").is_none());
    let invalid = rpc(
        &control,
        request("runtime", "", json!({"include_storage": true, "extra": 1})),
    );
    assert_eq!(invalid["data"]["code"], "invalid_request");
    let rejected = rpc(&socket, request("start", "", json!({})));
    assert_eq!(rejected["data"]["code"], "recovery_required");
    assert_eq!(rejected["data"]["recovery_required"], true);
    assert!(!root.join("memory.sqlite").exists());
    assert!(!root.join("runtime/graph-checkpoints.db").exists());
    assert!(!root.join("runtime/control").exists());
}

#[test]
fn damaged_storage_without_backup_returns_static_startup_error() {
    let temp = tempfile::tempdir().expect("create isolated damaged-store root");
    let root = temp.path();
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.join("claw.sock");
    let control = claw_api::host::control_socket_path(&socket).unwrap();
    let mut config = claw_config::Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.sqlite");
    let damaged = b"this is not a sqlite database";
    std::fs::write(&config.memory.path, damaged).unwrap();
    config.save(&root.join("config.toml")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(root)
        .args(["serve", "--principal", "operator", "--socket"])
        .arg(&socket)
        .env("FSQ_RESOURCE_PROFILE", "diagnostic")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let _server = wait_for_server(child, &socket);
    let runtime = rpc(&control, request("runtime", "", Value::Null));
    assert_eq!(runtime["type"], "result", "{runtime}");
    assert_eq!(runtime["data"]["mode"], "storage_recovery");
    assert_eq!(runtime["data"]["reconciliation_required"], true);
    eprintln!("damaged-store startup diagnostic: {runtime}");
    assert!(
        runtime["data"]["startup_error"]
            .as_str()
            .unwrap()
            .contains("paired backup"),
        "unexpected storage recovery diagnostic: {runtime}"
    );
    assert_eq!(std::fs::read(&config.memory.path).unwrap(), damaged);
    let rejected = rpc(&socket, request("start", "", json!({})));
    assert_eq!(rejected["data"]["code"], "recovery_required");
}

#[test]
fn private_host_projects_runs_and_replays_after_restart() {
    let temp = tempfile::tempdir().expect("create isolated runtime");
    let root = temp.path();
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.join("claw.sock");
    let model = root.join("model.sock");
    let model_listener = UnixListener::bind(&model).unwrap();
    model_listener.set_nonblocking(true).unwrap();
    let mut host = Command::new(env!("CARGO_BIN_EXE_claw"));
    host.current_dir(root)
        .args(["serve", "--principal", "operator", "--socket"])
        .arg(&socket)
        .arg("--model-socket")
        .arg(&model)
        .env("FSQ_RESOURCE_PROFILE", "diagnostic")
        .stdout(Stdio::null());

    #[cfg(feature = "microduck")]
    let (robotd, robotd_thread) = {
        let robotd = root.join("robotd.sock");
        host.arg("--microduck-socket").arg(&robotd);
        let listener = UnixListener::bind(&robotd).unwrap();
        let thread = std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let mut stream = BufReader::new(connection);
                let mut line = String::new();
                if stream.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                if line.trim() == "stop" {
                    break;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "robot.health");
                let response = json!({"jsonrpc":"2.0","id":1,"result":{"healthy":true}});
                if writeln!(stream.get_mut(), "{response}").is_err() {
                    break;
                }
            }
        });
        (robotd, thread)
    };

    let mut config = claw_config::Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.sqlite");
    #[cfg(not(feature = "microduck"))]
    {
        std::fs::write(
            root.join("SKILL.md"),
            "---
name: inspect
description: Find the workspace configuration
allowed_tools: [glob]
execution:
  steps:
    - action: glob
      args:
        pattern: {from: literal, value: config.toml}
---
Find the workspace configuration.",
        )
        .unwrap();
        config
            .extensions
            .skills
            .push(claw_config::SkillSourceConfig {
                path: root.to_path_buf(),
                required: true,
                timeout_ms: None,
            });
    }
    config
        .save(&root.join("config.toml"))
        .expect("write isolated configuration");

    let server = start(&mut host, &socket);
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let runtime = rpc(&socket, request("runtime", "", Value::Null));
    assert_eq!(runtime["type"], "result", "{runtime}");
    assert!(runtime["data"].get("storage_status").is_none());
    assert_eq!(runtime["data"]["resource_status"]["profile"], "diagnostic");
    assert_eq!(runtime["data"]["resource_status"]["online_allowed"], false);
    assert!(runtime["data"]["resource_status"]["memory_limit_bytes"].is_null());
    assert!(
        runtime["data"]["maintenance"]["attempts"]
            .as_u64()
            .is_some()
    );
    assert!(
        runtime["data"]["maintenance"]["completed"]
            .as_u64()
            .is_some()
    );
    assert_eq!(
        runtime["data"]["configuration"]["runtime"]["max_terminal_requests"],
        json!(config.runtime.max_terminal_requests)
    );
    assert_eq!(
        runtime["data"]["configuration"]["runtime"]["terminal_retention_days"],
        json!(config.runtime.terminal_retention_days)
    );
    assert_eq!(
        runtime["data"]["configuration"]["memory"]["max_entries"],
        json!(config.memory.max_entries)
    );
    assert_eq!(
        runtime["data"]["configuration"]["agent"]["max_concurrent_runs"],
        json!(config.agent.max_concurrent_runs)
    );
    let control = claw_api::host::control_socket_path(&socket).expect("control socket path");
    let sentinel = root.join("runtime/storage-observation-test.bin");
    std::fs::write(&sentinel, b"measured-storage-test").unwrap();
    let measured = rpc(
        &control,
        request("runtime", "", json!({"include_storage": true})),
    );
    assert_eq!(measured["type"], "result", "{measured}");
    assert!(
        measured["data"]["storage_status"]["unknown_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes >= b"measured-storage-test".len() as u64)
    );
    let without_scan = rpc(
        &control,
        request("runtime", "", json!({"include_storage": false})),
    );
    assert!(without_scan["data"].get("storage_status").is_none());
    let invalid = rpc(
        &control,
        request("runtime", "", json!({"include_storage": "true"})),
    );
    assert_eq!(invalid["data"]["code"], "invalid_request");

    let link = root.join("runtime/storage-observation-test-link");
    std::os::unix::fs::symlink(".", &link).unwrap();
    let normal = rpc(&control, request("runtime", "", Value::Null));
    assert_eq!(normal["type"], "result", "{normal}");
    assert!(normal["data"].get("storage_status").is_none());
    let failed = rpc(
        &control,
        request("runtime", "", json!({"include_storage": true})),
    );
    assert_eq!(failed["type"], "error", "{failed}");
    assert_eq!(failed["data"]["code"], "config");
    assert!(
        failed["data"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("unaccounted symlink"))
    );
    std::fs::remove_file(link).unwrap();
    let mut stalled = Vec::new();
    for _ in 0..32 {
        let mut stream = UnixStream::connect(&socket).expect("connect ordinary socket");
        stream.write_all(b"{").expect("write partial request");
        stalled.push(stream);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        rpc(&control, request("runtime", "", Value::Null))["type"],
        "result"
    );
    drop(stalled);
    let release_deadline = Instant::now() + TEST_TIMEOUT;
    loop {
        let recovered = UnixStream::connect(&socket).ok().and_then(|mut stream| {
            stream
                .set_read_timeout(Some(Duration::from_millis(200)))
                .ok()?;
            writeln!(stream, "{}", request("runtime", "", Value::Null)).ok()?;
            let mut line = String::new();
            (BufReader::new(stream).read_line(&mut line).ok()? > 0)
                .then(|| serde_json::from_str::<Value>(&line).ok())
                .flatten()
        });
        if recovered.is_some_and(|reply| reply["type"] == "result") {
            break;
        }
        assert!(
            Instant::now() < release_deadline,
            "ordinary slots were not released"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut command = json!({
        "thread_id":runtime["data"]["thread_id"],
        "request_id":"inspect-1",
        "user_message":"microduck health",
        "snapshot_fingerprint":runtime["data"]["snapshot_fingerprint"],
        "agent_id":null
    });
    #[cfg(not(feature = "microduck"))]
    {
        command["user_message"] = json!("inspect workspace");
        command["skill_invocations"] = json!([{"skill":"inspect","arguments":{}}]);
    }
    let mut forbidden = request("start", "", command.clone());
    forbidden["principal"] = json!("other");
    assert_eq!(rpc(&socket, forbidden)["data"]["code"], "forbidden");
    assert_eq!(
        rpc(&control, request("start", "", command.clone()))["data"]["code"],
        "forbidden"
    );
    let clock = claw_platform::resource::read_boot_clock().expect("boot clock");
    let received = clock.uptime_ms.saturating_sub(5_000);
    let mut invalid_budget = json!({
        "version":2,"principal":"operator","op":"start","body":command.clone(),
        "budget":{"boot_id":"other-boot","received_uptime_ms":received,
                  "deadline_uptime_ms":received + 35_000}
    });
    assert_eq!(
        rpc(&socket, invalid_budget.clone())["data"]["code"],
        "invalid_request"
    );
    let accepted = rpc(&socket, request("start", "", command.clone()));
    assert_eq!(accepted["type"], "result", "{accepted}");
    let id = accepted["data"]["run_id"].as_str().unwrap();
    let mut events = connect(&socket, &request("events", id, Value::Null));
    let first = frame(&mut events);
    assert_eq!(first["type"], "snapshot", "{first}");
    let mut event = first;
    while event["data"]["state"] != "completed_pending_ack" {
        assert_ne!(event["data"]["state"], "failed", "{event}");
        event = frame(&mut events);
        assert_eq!(event["data"]["run_id"], id);
    }
    let invalid_confirm = json!({"approved":true,"snapshot_fingerprint":"stale","sequence":0});
    assert_eq!(
        rpc(&socket, request("confirm", id, invalid_confirm))["data"]["code"],
        "conflict"
    );
    // ACK compacts the request and drops its message history.
    let pending = rpc(&socket, request("snapshot", id, Value::Null));
    assert_eq!(pending["type"], "result", "{pending}");
    let snapshot = &pending["data"];
    assert_eq!(snapshot["state"], "completed_pending_ack", "{snapshot}");
    assert_eq!(snapshot["ack_required"], true);
    assert_eq!(snapshot["run_id"], id);
    assert_eq!(snapshot["request_id"], command["request_id"]);
    let reply = snapshot["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .unwrap_or_else(|| panic!("missing final reply before ACK for run {id}: {snapshot}"));
    assert_eq!(reply["role"], "Assistant", "{reply}");
    let content = reply["content"].as_str().expect("assistant reply text");
    let output: Value = serde_json::from_str(content).expect("assistant reply JSON");
    #[cfg(feature = "microduck")]
    assert_eq!(output["healthy"], true, "{output}");
    #[cfg(not(feature = "microduck"))]
    {
        assert_eq!(output["outcome"], "succeeded", "{output}");
        let skill = &output["skills"][0];
        assert_eq!(skill["skill"], "inspect");
        assert_eq!(skill["outcome"], "succeeded");
        let step = &skill["steps"][0];
        assert_eq!(step["action"], "glob");
        assert_eq!(step["outcome"], "done");
        let message = step["message"].as_str().expect("glob result text");
        let paths: Vec<std::path::PathBuf> = serde_json::from_str(message).expect("glob path list");
        assert_eq!(paths, [root.join("config.toml")]);
    }
    assert_eq!(
        rpc(&socket, request("ack", id, Value::Null))["type"],
        "result"
    );
    let completed = rpc(&socket, request("snapshot", id, Value::Null));
    assert_eq!(completed["type"], "result", "{completed}");
    assert_eq!(completed["data"]["state"], "completed");
    assert_eq!(completed["data"]["ack_required"], false);
    assert_eq!(completed["data"]["messages"], json!([]), "{completed}");
    assert_eq!(completed["data"]["run_id"], id);
    assert_eq!(completed["data"]["request_id"], command["request_id"]);
    command["request_id"] = json!("inspect-v2");
    invalid_budget["body"] = command.clone();
    invalid_budget["budget"]["boot_id"] = json!(clock.boot_id);
    let accepted_v2 = rpc(&socket, invalid_budget);
    assert_eq!(accepted_v2["type"], "result", "{accepted_v2}");
    let id_v2 = accepted_v2["data"]["run_id"].as_str().unwrap();
    let mut events_v2 = connect(&socket, &request("events", id_v2, Value::Null));
    loop {
        let event = frame(&mut events_v2);
        let state = &event["data"]["state"];
        assert_ne!(state, "failed", "{event}");
        if state == "completed_pending_ack" {
            break;
        }
    }
    assert_eq!(
        rpc(&socket, request("ack", id_v2, Value::Null))["type"],
        "result"
    );
    command["request_id"] = json!("inspect-1");
    drop(server);
    for path in [&socket, &control] {
        if path.exists() {
            std::fs::remove_file(path).expect("remove socket after confirmed process exit");
        }
    }

    let mut denied_child = host
        .stderr(Stdio::piped())
        .spawn()
        .expect("start without a restart permit");
    let deadline = Instant::now() + TEST_TIMEOUT;
    while denied_child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = denied_child.kill();
            let _ = denied_child.wait();
            panic!("host without a restart permit did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let denied = denied_child
        .wait_with_output()
        .expect("collect denied host error");
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("重启登记失败"));
    assert!(!socket.exists());
    let restart_budget = claw_runtime::restart::RestartBudget::open(&root.join("runtime"))
        .expect("open restart budget");
    restart_budget
        .request_restart()
        .expect("grant restart after old process exited");

    let _restarted = start(&mut host, &socket);
    let replay = rpc(&socket, request("start", "", command.clone()));
    assert_eq!(replay["data"]["run_id"], id, "{replay}");
    assert_eq!(replay["data"]["replay"], true);

    command["request_id"] = json!("inspect-2");
    command["user_message"] = json!("online model request");
    command.as_object_mut().unwrap().remove("skill_invocations");
    let rejected = rpc(&socket, request("start", "", command));
    assert_eq!(rejected["data"]["code"], "unavailable", "{rejected}");
    assert_eq!(
        model_listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    #[cfg(feature = "microduck")]
    {
        let mut stop = UnixStream::connect(&robotd).expect("connect fixture");
        stop.write_all(b"stop\n").expect("stop fixture");
        robotd_thread.join().expect("fixture thread");
    }
}
