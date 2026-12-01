#![cfg(unix)]

use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use claw_api::host::{HOST_PROTOCOL_VERSION, HostFrame, HostFrameKind, HostOperation, HostRequest};
use claw_api::{ClawError, RuntimeErrorInfo};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UnixListener};
use tokio::time::{sleep, timeout};

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

struct Fixture {
    directory: PathBuf,
    control: PathBuf,
    gateway: Option<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.gateway.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.control);
        let _ = std::fs::remove_dir(&self.directory);
    }
}

#[tokio::test]
async fn terminal_cancel_preserves_structured_host_error_over_http() {
    let directory = std::env::temp_dir().join(format!(
        "claw-cancel-http-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .expect("create private fixture directory");
    let socket = directory.join("runtime.sock");
    let control = claw_api::host::control_socket_path(&socket).unwrap();
    let mut fixture = Fixture {
        directory,
        control,
        gateway: None,
    };
    let backend = UnixListener::bind(&fixture.control).expect("bind host control fixture");
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    fixture.gateway = Some(
        Command::new(env!("CARGO_BIN_EXE_claw-gateway"))
            .current_dir(&fixture.directory)
            .env("FSQ_GATEWAY_SOCKET", &socket)
            .env("FSQ_GATEWAY_PRINCIPAL", "operator")
            .env("FSQ_GATEWAY_TOKEN", "terminal-contract-token")
            .env("FSQ_GATEWAY_LISTEN", address.to_string())
            .env("FSQ_RESOURCE_PROFILE", "diagnostic")
            .env("FSQ_GATEWAY_MODEL_SOCKET", "")
            .env("FSQ_GATEWAY_MODEL_URL", "")
            .env_remove("FSQ_GATEWAY_MODEL_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("start the real gateway executable"),
    );
    timeout(TEST_TIMEOUT, async {
        loop {
            assert!(
                fixture
                    .gateway
                    .as_mut()
                    .unwrap()
                    .try_wait()
                    .unwrap()
                    .is_none(),
                "gateway exited before accepting HTTP"
            );
            if TcpStream::connect(address).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("gateway readiness deadline");

    let expected = serde_json::to_value(RuntimeErrorInfo::from_error(&ClawError::Config(
        "run 'original' is already terminal".into(),
    )))
    .unwrap();
    let reason = json!({"reason":"contract probe after terminal completion"});
    let host = async {
        let (stream, _) = backend.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let request: HostRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(request.version, HOST_PROTOCOL_VERSION);
        assert_eq!(request.principal, "operator");
        assert_eq!(request.op, HostOperation::Cancel);
        assert_eq!(request.run_id, "original");
        assert_eq!(request.body, reason);
        let frame = HostFrame {
            kind: HostFrameKind::Error,
            data: expected.clone(),
        };
        let mut bytes = serde_json::to_vec(&frame).unwrap();
        bytes.push(b'\n');
        reader.get_mut().write_all(&bytes).await.unwrap();
    };
    let http = async {
        let response = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TEST_TIMEOUT)
            .build()
            .unwrap()
            .post(format!("http://{address}/v1/runs/original/cancel"))
            .bearer_auth("terminal-contract-token")
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&reason).unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
        assert_eq!(response.headers()["content-type"], "application/json");
        assert!(!response.headers().contains_key("retry-after"));
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(body, expected);
        assert_eq!(body["code"], "config");
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("already terminal")
        );
        assert_eq!(body["retryable"], false);
        assert_eq!(body["recovery_required"], false);
        assert!(body["audit_reference"].is_null());
    };
    timeout(TEST_TIMEOUT, async { tokio::join!(host, http) })
        .await
        .expect("HTTP and host fixture deadline");
}
