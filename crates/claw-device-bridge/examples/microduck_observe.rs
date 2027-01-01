//! Finite, read-only sampling. See integrations/microduck/README.md.
use std::process::ExitCode;

#[cfg(target_os = "linux")]
#[path = "microduck_observe/monitor.rs"]
mod monitor;

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("microduck_observe requires a Unix socket");
    ExitCode::FAILURE
}

#[cfg(unix)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some((socket, slots, period_ms)) = probe::arguments() else {
        eprintln!(
            "Usage: microduck_observe ABSOLUTE_AGENT_SOCKET SLOTS(1..4096) PERIOD_MS(20..1000)"
        );
        #[cfg(target_os = "linux")]
        eprintln!("       microduck_observe --monitor ABSOLUTE_OPERATOR_SOCKET FRAMES(1..4096)");
        return ExitCode::from(2);
    };
    let out = std::io::stdout().lock();
    let result = match period_ms {
        Some(period) => probe::capture(&socket, slots, period, out).await,
        #[cfg(target_os = "linux")]
        None => monitor::capture(&socket, slots, out).await,
        #[cfg(not(target_os = "linux"))]
        None => return ExitCode::from(2),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("microduck_observe: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
mod probe {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use claw_device_bridge::microduck_agent::{AgentClient, AgentError, Observation, RobotState};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::time::Instant;

    #[derive(Deserialize)]
    struct Sensors {
        t_ns: Option<u64>,
        joints: Option<Vec<f64>>,
        imu: Option<Imu>,
        #[serde(flatten)]
        robot: RobotState,
    }

    #[derive(Deserialize)]
    struct Imu {
        gyro: Option<[f64; 3]>,
        quat: Option<[f64; 4]>,
    }

    pub(super) fn arguments() -> Option<(PathBuf, u32, Option<u64>)> {
        let mut args = std::env::args_os().skip(1).peekable();
        let monitor = cfg!(target_os = "linux") && args.next_if(|a| a == "--monitor").is_some();
        let socket = PathBuf::from(args.next()?);
        let slots = args.next()?.to_str()?.parse().ok()?;
        let period_ms = if monitor {
            None
        } else {
            Some(args.next()?.to_str()?.parse().ok()?)
        };
        (socket.is_absolute()
            && (1..=4096).contains(&slots)
            && period_ms.is_none_or(|ms| (20..=1000).contains(&ms))
            && args.next().is_none())
        .then_some((socket, slots, period_ms))
    }

    fn sample(frame: Observation<Sensors>) -> Result<Value, &'static str> {
        if frame.session.trim().is_empty() || frame.session.chars().count() > 128 {
            return Err("invalid session identifier");
        }
        if frame.observation == 0 {
            return Err("invalid observation number");
        }
        let state = frame.state.as_ref();
        if let Some(ns) = state.and_then(|s| s.t_ns)
            && (ns == 0 || ns / 1_000_000 != frame.captured_ms)
        {
            return Err("inconsistent capture timestamps");
        }
        let joints = state
            .and_then(|s| s.joints.as_ref())
            .filter(|v| !v.is_empty());
        let velocities = state.and_then(|s| s.robot.velocities.as_ref());
        if joints.is_some_and(|v| v.len() > 128) || velocities.is_some_and(|v| v.len() > 128) {
            return Err("joint vector exceeds 128 axes");
        }
        let imu = state.and_then(|s| s.imu.as_ref());
        let control = state.and_then(|s| s.robot.control_loop.as_ref());
        let mut signals = json!({
            "joint_positions": joints,
            "imu_gyro": imu.and_then(|v| v.gyro),
            "imu_quat": imu.and_then(|v| v.quat),
            "loop_hz": control.map(|v| v.hz),
            "loop_missed": control.map(|v| v.missed),
        });
        if let Some(values) = velocities {
            signals["joint_velocities"] = json!(values);
        }
        Ok(json!({
            "session": frame.session,
            "sequence": frame.observation,
            "captured_ms": frame.captured_ms,
            "signals": signals,
        }))
    }

    pub(super) async fn capture(
        socket: &Path,
        slots: u32,
        period_ms: u64,
        mut out: impl Write,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let header = json!({
            "schema": "claw.observations.v1", "source": "microduck.fake_io",
            "period_ms": period_ms, "slots": slots,
        });
        writeln!(out, "{header}")?;
        let mut client = AgentClient::connect(socket, Duration::from_millis(500)).await?;
        let period = Duration::from_millis(period_ms);
        let origin = Instant::now();
        for slot in 0..slots {
            let planned = origin + period * slot;
            // This single-purpose probe has no outstanding I/O between requests.
            // Sleep on the OS clock to avoid rounding the deadline to a Tokio timer tick.
            if let Some(remaining) = planned.checked_duration_since(Instant::now()) {
                std::thread::sleep(remaining);
            }
            let started = Instant::now();
            // Once the next tick is closer, wait for it instead of issuing catch-up reads.
            if started >= planned + period / 2 {
                continue;
            }
            let response = client.observe_as::<Sensors>().await;
            let latency = started.elapsed();
            let result: Result<_, Box<dyn std::error::Error>> = match response {
                Ok(frame) => sample(frame).map_err(Into::into),
                Err(AgentError::Rejected {
                    code: -32000,
                    message,
                }) if matches!(message.as_str(), "busy" | "observation unavailable") => {
                    Ok(json!({"error": message}))
                }
                Err(error) => Err(error.into()),
            };
            // Keep the failed attempt in the latency distribution, even on a fatal error.
            let (mut row, failure) = match result {
                Ok(row) => (row, None),
                Err(error) => {
                    let reason: String = error.to_string().chars().take(256).collect();
                    (json!({"error": reason}), Some(error))
                }
            };
            row["slot"] = json!(slot);
            row["started_us"] = json!((started - origin).as_micros());
            row["latency_us"] = json!(latency.as_micros());
            writeln!(out, "{row}")?;
            if let Some(error) = failure {
                return Err(error);
            }
        }
        writeln!(out, "{{\"end\":true}}")?;
        out.flush()?;
        Ok(())
    }

    #[tokio::test]
    async fn records_only_observations_including_the_final_failed_attempt()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        let path = std::env::temp_dir().join(format!("claw-observe-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path)?;
        let daemon = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            for id in 1..=2 {
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "agent.observe");
                assert_eq!(request["id"], id);
                if id == 1 {
                    let reply = json!({"jsonrpc":"2.0", "id":1, "result":{
                        "session":"s", "observation":3, "captured_ms":6,
                        "state":{"t_ns":6_012_345, "joints":[0.3], "imu":{"gyro":[1,0,0]}}
                    }});
                    stream
                        .get_mut()
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        let mut out = Vec::new();
        let result = capture(&path, 2, 200, &mut out).await;
        std::fs::remove_file(path)?;
        tokio::time::timeout(Duration::from_secs(2), daemon).await??;
        assert!(result.is_err());
        let rows: Vec<Value> = std::str::from_utf8(&out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["schema"], "claw.observations.v1");
        assert_eq!(rows[1]["signals"]["joint_positions"], json!([0.3]));
        assert_eq!(rows[1]["signals"]["imu_gyro"], json!([1.0, 0.0, 0.0]));
        assert!(rows[1]["signals"]["imu_quat"].is_null());
        assert_eq!(rows[2]["slot"], 1);
        assert!(rows[2]["error"].is_string());
        assert!(rows[2]["latency_us"].is_u64());
        Ok(())
    }
}
