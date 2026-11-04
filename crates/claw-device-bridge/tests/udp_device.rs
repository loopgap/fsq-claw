use std::time::Duration;

use claw_device_bridge::udp::{MAX_UDP_DATAGRAM_BYTES, UdpDevice, UdpDeviceConfig};
use claw_device_bridge::{Device, DeviceError, DeviceMessage};
use tokio::net::UdpSocket;

#[tokio::test]
async fn oversized_datagram_is_rejected_before_io() {
    let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut device = UdpDevice::new(UdpDeviceConfig {
        local_addr: "127.0.0.1:0".parse().unwrap(),
        remote_addr: receiver.local_addr().unwrap(),
        name: "telemetry".to_string(),
    });
    device.connect().await.unwrap();

    let error = device
        .write(
            &DeviceMessage::tx(vec![0_u8; MAX_UDP_DATAGRAM_BYTES + 1]),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, DeviceError::InvalidMessage(_)));
    let mut byte = [0_u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(100), receiver.recv(&mut byte))
            .await
            .is_err(),
        "oversized datagram reached the wire"
    );
}

#[tokio::test]
async fn disconnect_releases_the_local_socket() {
    let probe = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local_addr = probe.local_addr().unwrap();
    drop(probe);
    let remote = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut device = UdpDevice::new(UdpDeviceConfig {
        local_addr,
        remote_addr: remote.local_addr().unwrap(),
        name: "telemetry".to_string(),
    });
    device.connect().await.unwrap();

    device.disconnect().await.unwrap();

    UdpSocket::bind(local_addr)
        .await
        .expect("disconnect must release the UDP socket");
}
