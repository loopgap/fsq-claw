#![cfg(all(unix, feature = "headless"))]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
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

fn start(root: &Path, socket: &Path, model: &Path) -> Server {
    let child = Command::new(env!("CARGO_BIN_EXE_claw"))
        .current_dir(root)
        .args(["serve", "--principal", "operator", "--socket"])
        .arg(socket)
        .arg("--model-socket")
        .arg(model)
        .stdout(Stdio::null())
        .spawn()
        .expect("start the headless Claw executable");
    let mut server = Server(child);
    let deadline = Instant::now() + TEST_TIMEOUT;
    while !std::fs::metadata(socket)
        .is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == 0o600)
    {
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
fn private_host_projects_runs_and_replays_after_restart() {
    let temp = tempfile::tempdir().expect("create isolated runtime");
    let root = temp.path();
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.join("claw.sock");
    let model = root.join("model.sock");
    let listener = UnixListener::bind(&model).unwrap();
    let (slow_entered, slow_call) = mpsc::channel();
    let (slow_dropped, slow_disconnect) = mpsc::channel();
    std::thread::spawn(move || {
        for connection in listener.incoming().flatten() {
            let mut stream = BufReader::new(connection);
            let mut line = String::new();
            if stream.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let model_request: Value = serde_json::from_str(&line).unwrap();
            let messages = model_request["body"]["messages"].as_array().unwrap();
            if messages
                .iter()
                .any(|message| message["content"] == "slow model")
            {
                slow_entered.send(()).unwrap();
                stream
                    .get_ref()
                    .set_read_timeout(Some(TEST_TIMEOUT))
                    .unwrap();
                let mut next = String::new();
                slow_dropped
                    .send(stream.read_line(&mut next).unwrap_or(1) == 0)
                    .unwrap();
                continue;
            }
            let response =
                json!({"type":"result","data":{"content":"observed","finish_reason":"stop"}});
            if writeln!(stream.get_mut(), "{response}").is_err() {
                break;
            }
        }
    });

    let mut config = claw_config::Config::default();
    config.workspace.root = root.to_path_buf();
    config.workspace.memory_dir = root.join("runtime");
    config.workspace.logs_dir = root.join("logs");
    config.workspace.temp_dir = root.join("temp");
    config.memory.path = root.join("memory.sqlite");
    config
        .save(&root.join("config.toml"))
        .expect("write isolated configuration");

    let server = start(root, &socket, &model);
    assert_eq!(
        std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let runtime = rpc(&socket, request("runtime", "", Value::Null));
    assert_eq!(runtime["type"], "result", "{runtime}");
    let mut command = json!({
        "thread_id":runtime["data"]["thread_id"],
        "request_id":"inspect-1",
        "user_message":"inspect fixture",
        "snapshot_fingerprint":runtime["data"]["snapshot_fingerprint"],
        "agent_id":null
    });
    let mut forbidden = request("start", "", command.clone());
    forbidden["principal"] = json!("other");
    assert_eq!(rpc(&socket, forbidden)["data"]["code"], "forbidden");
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
    assert_eq!(
        rpc(&socket, request("ack", id, Value::Null))["type"],
        "result"
    );
    assert_eq!(
        rpc(&socket, request("snapshot", id, Value::Null))["data"]["state"],
        "completed"
    );
    drop(server);
    if socket.exists() {
        std::fs::remove_file(&socket).expect("remove socket after confirmed process exit");
    }

    let _restarted = start(root, &socket, &model);
    let replay = rpc(&socket, request("start", "", command.clone()));
    assert_eq!(replay["data"]["run_id"], id, "{replay}");
    assert_eq!(replay["data"]["replay"], true);

    command["request_id"] = json!("inspect-2");
    command["user_message"] = json!("slow model");
    let accepted = rpc(&socket, request("start", "", command));
    assert_eq!(accepted["type"], "result", "{accepted}");
    let id = accepted["data"]["run_id"].as_str().unwrap();
    slow_call
        .recv_timeout(TEST_TIMEOUT)
        .expect("model is in flight");
    let cancelled = rpc(
        &socket,
        request("cancel", id, json!({"reason":"test cancellation"})),
    );
    assert_eq!(cancelled["type"], "result", "{cancelled}");
    assert!(
        slow_disconnect
            .recv_timeout(TEST_TIMEOUT)
            .expect("model connection closed")
    );
    let mut events = connect(&socket, &request("events", id, Value::Null));
    loop {
        let event = frame(&mut events);
        if event["data"]["state"] == "cancelled" {
            break;
        }
        assert!(
            matches!(
                event["data"]["state"].as_str(),
                Some("accepted" | "running" | "cancelling")
            ),
            "{event}"
        );
    }
}
