use std::sync::Arc;
use std::time::Duration;

use claw_device_bridge::tcp::{MAX_TCP_FRAME_BYTES, TcpDevice, TcpDeviceConfig};
use claw_device_bridge::{Device, DeviceError, DeviceMessage};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[tokio::test]
async fn pending_read_does_not_block_safety_write() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut length = [0_u8; 4];
        tokio::time::timeout(Duration::from_secs(1), stream.read_exact(&mut length))
            .await
            .expect("safety write was blocked by the pending read")
            .unwrap();
        let mut payload = vec![0_u8; u32::from_be_bytes(length) as usize];
        stream.read_exact(&mut payload).await.unwrap();
        payload
    });

    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();
    let device = Arc::new(device);

    let pending_read = tokio::spawn({
        let device = Arc::clone(&device);
        async move { device.read(Duration::from_secs(5)).await }
    });
    tokio::time::sleep(Duration::from_millis(25)).await;

    device
        .write(&DeviceMessage::tx(b"stop"), Duration::from_millis(200))
        .await
        .expect("safety write must not wait for telemetry read");

    assert_eq!(server.await.unwrap(), b"stop");
    pending_read.abort();
}

#[tokio::test]
async fn partial_frame_survives_a_read_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&9_u32.to_be_bytes()).await.unwrap();
        stream.write_all(b"te").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        stream.write_all(b"lemetry").await.unwrap();
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();

    assert!(device.read(Duration::from_millis(50)).await.is_err());
    let message = device.read(Duration::from_secs(1)).await.unwrap();

    assert_eq!(message.payload, b"telemetry");
    server.await.unwrap();
}

#[tokio::test]
async fn timed_out_read_does_not_keep_a_detached_reader() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (prefix_tx, prefix_rx) = oneshot::channel();
    let (remainder_tx, remainder_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&9_u32.to_be_bytes()).await.unwrap();
        stream.write_all(b"te").await.unwrap();
        prefix_tx.send(()).unwrap();
        remainder_rx.await.unwrap();
        stream.write_all(b"lemetry").await.unwrap();
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();
    assert_eq!(
        device.local_work_lifetime(),
        claw_api::ToolLocalWorkLifetime::FutureOwnsWork
    );
    prefix_rx.await.unwrap();
    let timeout = Duration::from_millis(50);
    assert!(matches!(
        device.read(timeout).await,
        Err(DeviceError::TimedOut(value)) if value == timeout
    ));
    remainder_tx.send(()).unwrap();
    let message = tokio::time::timeout(Duration::from_secs(2), device.read(Duration::from_secs(1)))
        .await
        .expect("the timed-out reader must not retain the stream")
        .unwrap();
    assert_eq!(message.payload, b"telemetry");
    server.await.unwrap();
}

#[tokio::test]
async fn maximum_read_timeout_does_not_overflow_the_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&4_u32.to_be_bytes()).await.unwrap();
        stream.write_all(b"safe").await.unwrap();
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();

    let message = device.read(Duration::MAX).await.unwrap();

    assert_eq!(message.payload, b"safe");
    server.await.unwrap();
}

#[tokio::test]
async fn oversized_outbound_frame_is_rejected_before_io() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut byte = [0_u8; 1];
        tokio::time::timeout(Duration::from_millis(100), stream.read(&mut byte)).await
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();

    let error = device
        .write(
            &DeviceMessage::tx(vec![0_u8; MAX_TCP_FRAME_BYTES + 1]),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, DeviceError::InvalidMessage(_)));
    assert!(
        server.await.unwrap().is_err(),
        "oversized frame reached the wire"
    );
}

#[tokio::test]
async fn oversized_inbound_length_is_rejected_without_reading_payload() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream
            .write_all(&((MAX_TCP_FRAME_BYTES + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();

    let error = device.read(Duration::from_secs(1)).await.unwrap_err();

    assert!(matches!(error, DeviceError::InvalidMessage(_)));
    assert!(!device.is_connected());
    assert!(matches!(
        device.read(Duration::from_secs(1)).await,
        Err(DeviceError::NotConnected)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn write_timeout_poisons_connection_before_reuse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        drop(stream);
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut length = [0_u8; 4];
        stream.read_exact(&mut length).await.unwrap();
        let mut payload = vec![0_u8; u32::from_be_bytes(length) as usize];
        stream.read_exact(&mut payload).await.unwrap();
        payload
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();

    let error = device
        .write(&DeviceMessage::tx(b"motion"), Duration::ZERO)
        .await
        .unwrap_err();

    assert!(matches!(error, DeviceError::TimedOut(timeout) if timeout.is_zero()));
    assert!(!device.is_connected());
    assert!(matches!(
        device
            .write(&DeviceMessage::tx(b"stop"), Duration::from_secs(1))
            .await,
        Err(DeviceError::NotConnected)
    ));
    assert!(matches!(
        device.read(Duration::from_secs(1)).await,
        Err(DeviceError::NotConnected)
    ));

    device.connect().await.unwrap();
    device
        .write(&DeviceMessage::tx(b"stop"), Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(server.await.unwrap(), b"stop");
}

#[tokio::test]
async fn pending_read_cannot_return_a_frame_after_write_poison() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (prefix_sent_tx, prefix_sent_rx) = oneshot::channel();
    let (send_remainder_tx, send_remainder_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.write_all(&9_u32.to_be_bytes()).await.unwrap();
        stream.write_all(b"te").await.unwrap();
        prefix_sent_tx.send(()).unwrap();
        send_remainder_rx.await.unwrap();
        stream.write_all(b"lemetry").await.unwrap();
    });

    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();
    let device = Arc::new(device);
    let pending_read = tokio::spawn({
        let device = Arc::clone(&device);
        async move { device.read(Duration::from_secs(5)).await }
    });
    prefix_sent_rx.await.unwrap();

    let lock_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    loop {
        match tokio::time::timeout(Duration::from_millis(10), device.read(Duration::ZERO)).await {
            Err(_) => break,
            Ok(Err(DeviceError::TimedOut(_))) => {
                assert!(
                    tokio::time::Instant::now() < lock_deadline,
                    "pending read never acquired the old reader"
                );
                tokio::task::yield_now().await;
            }
            result => panic!("unexpected reader-lock probe result: {result:?}"),
        }
    }

    let error = device
        .write(&DeviceMessage::tx(b"motion"), Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(error, DeviceError::TimedOut(timeout) if timeout.is_zero()));
    send_remainder_tx.send(()).unwrap();

    let read_result = tokio::time::timeout(Duration::from_secs(1), pending_read)
        .await
        .expect("pending read did not observe connection poison")
        .unwrap();
    assert!(matches!(read_result, Err(DeviceError::NotConnected)));
    server.await.unwrap();
}

#[tokio::test]
async fn read_error_poisons_connection_before_reuse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_zero_linger().unwrap();
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();
    server.await.unwrap();

    let error = device.read(Duration::from_secs(1)).await.unwrap_err();

    assert!(matches!(error, DeviceError::ReadFailed(_)));
    assert!(!device.is_connected());
    assert!(matches!(
        device
            .write(&DeviceMessage::tx(b"stop"), Duration::from_secs(1))
            .await,
        Err(DeviceError::NotConnected)
    ));
    assert!(matches!(
        device.read(Duration::from_secs(1)).await,
        Err(DeviceError::NotConnected)
    ));
}

#[tokio::test]
async fn write_io_error_poisons_connection_before_reuse() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_zero_linger().unwrap();
    });
    let mut device = TcpDevice::new(TcpDeviceConfig {
        addr,
        name: "robot".to_string(),
    });
    device.connect().await.unwrap();
    server.await.unwrap();

    let payload = vec![0_u8; 64 * 1024];
    let mut observed_error = None;
    for _ in 0..16 {
        match device
            .write(&DeviceMessage::tx(payload.clone()), Duration::from_secs(1))
            .await
        {
            Ok(()) => tokio::time::sleep(Duration::from_millis(10)).await,
            Err(error) => {
                observed_error = Some(error);
                break;
            }
        }
    }

    assert!(matches!(observed_error, Some(DeviceError::WriteFailed(_))));
    assert!(!device.is_connected());
    assert!(matches!(
        device
            .write(&DeviceMessage::tx(b"stop"), Duration::from_secs(1))
            .await,
        Err(DeviceError::NotConnected)
    ));
}
