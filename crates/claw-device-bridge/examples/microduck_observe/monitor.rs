//! Passive Linux timing trace. Only robotd's operator socket publishes robot.state.
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use claw_device_bridge::microduck_agent::LoopState;
use rustix::time::{ClockId, clock_gettime};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_FRAME: usize = 65_536;
type Error = Box<dyn std::error::Error>;

// Match robotd's t_ns clock, including on boards that have suspended.
fn now_ns() -> u64 {
    let stamp = clock_gettime(ClockId::Monotonic);
    stamp.tv_sec as u64 * 1_000_000_000 + stamp.tv_nsec as u64
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Notification<'a> {
    jsonrpc: &'a str,
    method: &'a str,
    params: Timing,
}

#[derive(Deserialize)]
struct Timing {
    t_ns: u64,
    #[serde(rename = "loop")]
    control: LoopState,
}

async fn read_frame(
    reader: &mut (impl AsyncBufRead + Unpin),
    buf: &mut Vec<u8>,
) -> Result<(), Error> {
    buf.clear();
    timeout(
        TIMEOUT,
        reader.take((MAX_FRAME + 1) as u64).read_until(b'\n', buf),
    )
    .await??;
    if buf.len() > MAX_FRAME || buf.last() != Some(&b'\n') {
        return Err("oversized or incomplete robotd frame".into());
    }
    Ok(())
}

pub(super) async fn capture(socket: &Path, frames: u32, mut out: impl Write) -> Result<(), Error> {
    let mut stream = timeout(TIMEOUT, UnixStream::connect(socket)).await??;
    let request = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"robot.subscribe\",\"params\":{}}\n";
    timeout(TIMEOUT, stream.write_all(request)).await??;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::with_capacity(4096);
    read_frame(&mut reader, &mut buf).await?;
    let ack: Value = serde_json::from_slice(&buf)?;
    if ack["jsonrpc"] != "2.0"
        || ack["id"] != 1
        || ack.get("error").is_some()
        || ack["result"]["accepted"] != true
    {
        return Err("robot.subscribe was not accepted".into());
    }
    writeln!(
        out,
        "{}",
        json!({"schema":"claw.monitor.v1", "frames":frames})
    )?;
    let mut previous = 0;
    for _ in 0..frames {
        read_frame(&mut reader, &mut buf).await?;
        let received = now_ns();
        let event: Notification<'_> = serde_json::from_slice(&buf)?;
        let state = event.params;
        if event.jsonrpc != "2.0"
            || event.method != "robot.state"
            || state.t_ns <= previous
            || state.t_ns > received
        {
            return Err("unexpected robot.state notification or capture timestamp".into());
        }
        previous = state.t_ns;
        let ready = now_ns();
        let row = json!({
            "captured_ns": state.t_ns, "received_ns": received, "ready_ns": ready,
            "loop_hz": state.control.hz, "loop_missed": state.control.missed,
        });
        writeln!(out, "{row}")?;
    }
    writeln!(out, "{{\"end\":true}}")?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
async fn capture_reply(
    reply: String,
    frames: u32,
    hold_open: bool,
) -> Result<(Result<(), Error>, Vec<u8>), Error> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::net::UnixListener;

    static NEXT_SOCKET: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "claw-monitor-{}-{}.sock",
        std::process::id(),
        NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
    ));
    let listener = UnixListener::bind(&path)?;
    let daemon = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        BufReader::new(&mut socket)
            .read_line(&mut request)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&request).unwrap(),
            json!({"jsonrpc":"2.0","id":1,"method":"robot.subscribe","params":{}})
        );
        socket.write_all(reply.as_bytes()).await.unwrap();
        if hold_open {
            let mut extra = Vec::new();
            socket.read_to_end(&mut extra).await.unwrap();
            assert!(extra.is_empty());
        }
    });
    let mut out = Vec::new();
    let result = timeout(Duration::from_secs(2), capture(&path, frames, &mut out)).await;
    std::fs::remove_file(path)?;
    timeout(Duration::from_secs(2), daemon).await??;
    Ok((result?, out))
}

#[tokio::test]
async fn subscribes_once_and_rejects_replayed_frames() -> Result<(), Error> {
    let ack = json!({"jsonrpc":"2.0","id":1,"result":{"accepted":true}});
    let frame = |ns| {
        json!({"jsonrpc":"2.0","method":"robot.state","params":{
        "t_ns":ns,"loop":{"hz":49.5,"missed":2},"skeleton":[1,2,3]}})
    };
    let reply = format!("{ack}\n{}\n{}\n{}\n", frame(1), frame(2), frame(2));
    let (result, out) = capture_reply(reply, 3, false).await?;
    assert!(result.unwrap_err().to_string().contains("timestamp"));
    let rows = serde_json::Deserializer::from_slice(&out)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["schema"], "claw.monitor.v1");
    assert_eq!(rows[2]["captured_ns"], 2);
    assert_eq!(rows[2]["loop_missed"], 2);
    assert!(rows[2].get("observation").is_none());
    assert!(rows[2]["ready_ns"].as_u64() >= rows[2]["received_ns"].as_u64());
    let mut buf = Vec::new();
    assert!(read_frame(&mut &b"short"[..], &mut buf).await.is_err());
    assert!(
        read_frame(&mut vec![b'x'; MAX_FRAME + 1].as_slice(), &mut buf)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn records_accepted_frames_and_normal_end() -> Result<(), Error> {
    let ack = json!({"jsonrpc":"2.0","id":1,"result":{"accepted":true}});
    let frame = json!({"jsonrpc":"2.0","method":"robot.state","params":{
        "t_ns":1,"loop":{"hz":49.5,"missed":2}}});
    let (result, out) = capture_reply(format!("{ack}\n{frame}\n"), 1, false).await?;
    result?;
    let rows = serde_json::Deserializer::from_slice(&out)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], json!({"schema":"claw.monitor.v1","frames":1}));
    assert_eq!(rows[1]["captured_ns"], 1);
    assert_eq!(rows[1]["loop_hz"], 49.5);
    assert_eq!(rows[1]["loop_missed"], 2);
    assert!(rows[1]["received_ns"].as_u64() >= rows[1]["captured_ns"].as_u64());
    assert!(rows[1]["ready_ns"].as_u64() >= rows[1]["received_ns"].as_u64());
    assert_eq!(rows[2], json!({"end":true}));
    Ok(())
}

#[tokio::test]
async fn rejects_subscription_before_writing_output() -> Result<(), Error> {
    for ack in [
        json!({"jsonrpc":"2.0","id":1,"result":{"accepted":false}}),
        json!({"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"busy"}}),
    ] {
        let (result, out) = capture_reply(format!("{ack}\n"), 1, false).await?;
        assert_eq!(
            result.unwrap_err().to_string(),
            "robot.subscribe was not accepted"
        );
        assert!(out.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn times_out_stalled_stream_without_normal_end() -> Result<(), Error> {
    let ack = json!({"jsonrpc":"2.0","id":1,"result":{"accepted":true}});
    let (result, out) = capture_reply(format!("{ack}\n"), 1, true).await?;
    assert!(
        result
            .unwrap_err()
            .downcast_ref::<tokio::time::error::Elapsed>()
            .is_some()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out)?,
        json!({"schema":"claw.monitor.v1","frames":1})
    );
    Ok(())
}

#[tokio::test]
async fn rejects_eof_without_normal_end() -> Result<(), Error> {
    let ack = json!({"jsonrpc":"2.0","id":1,"result":{"accepted":true}});
    let (result, out) = capture_reply(format!("{ack}\n"), 1, false).await?;
    assert_eq!(
        result.unwrap_err().to_string(),
        "oversized or incomplete robotd frame"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out)?,
        json!({"schema":"claw.monitor.v1","frames":1})
    );
    Ok(())
}
