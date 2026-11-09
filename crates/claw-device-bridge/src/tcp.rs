//! TCP device transport.
//!
//! Connects to a TCP endpoint and exchanges framed messages.
//! Uses length-prefixed framing (4-byte big-endian length header).

use async_trait::async_trait;
use bytes::{Buf, BufMut, BytesMut};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Mutex;

use crate::error::DeviceError;
use crate::traits::{Device, DeviceInfo, DeviceMessage};

/// Maximum accepted TCP frame payload.
///
/// Keeping the transport bound explicit prevents an untrusted peer from
/// forcing desktop-sized allocations on a future embedded target.
pub const MAX_TCP_FRAME_BYTES: usize = 1024 * 1024;

type GenerationSlot<T> = Mutex<Option<(u64, Arc<Mutex<T>>)>>;

/// Configuration for a TCP device connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TcpDeviceConfig {
    /// Remote address to connect to.
    pub addr: SocketAddr,
    /// Device name for identification.
    pub name: String,
}

/// TCP device transport with length-prefixed framing.
pub struct TcpDevice {
    config: TcpDeviceConfig,
    reader: GenerationSlot<TcpReader>,
    writer: GenerationSlot<OwnedWriteHalf>,
    connected: Arc<AtomicBool>,
    generation: AtomicU64,
}

struct TcpReader {
    stream: OwnedReadHalf,
    buffer: BytesMut,
}

impl TcpDevice {
    /// Create a new TCP device with the given configuration.
    #[must_use]
    pub fn new(config: TcpDeviceConfig) -> Self {
        Self {
            config,
            reader: Mutex::new(None),
            writer: Mutex::new(None),
            connected: Arc::new(AtomicBool::new(false)),
            generation: AtomicU64::new(0),
        }
    }

    fn is_generation_current(&self, generation: u64) -> bool {
        self.connected.load(Ordering::SeqCst)
            && self.generation.load(Ordering::SeqCst) == generation
    }

    /// Mark the current stream unusable and drop both halves.
    ///
    /// Callers must release any inner reader/writer guard first so a concurrent
    /// disconnect cannot form an outer-slot/inner-stream lock cycle.
    async fn poison_connection(&self, generation: u64) {
        if self
            .generation
            .compare_exchange(
                generation,
                generation.wrapping_add(1),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        self.connected.store(false, Ordering::SeqCst);
        let mut reader = self.reader.lock().await;
        if reader
            .as_ref()
            .is_some_and(|(slot_generation, _)| *slot_generation == generation)
        {
            drop(reader.take());
        }
        drop(reader);
        let mut writer = self.writer.lock().await;
        if writer
            .as_ref()
            .is_some_and(|(slot_generation, _)| *slot_generation == generation)
        {
            drop(writer.take());
        }
    }
}

#[async_trait]
impl Device for TcpDevice {
    async fn connect(&mut self) -> Result<(), DeviceError> {
        if self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::AlreadyConnected);
        }

        let stream = tokio::time::timeout(
            Duration::from_secs(10),
            TcpStream::connect(self.config.addr),
        )
        .await
        .map_err(|_| DeviceError::TimedOut(Duration::from_secs(10)))?
        .map_err(|e| DeviceError::ConnectionFailed(e.to_string()))?;

        let (reader, writer) = stream.into_split();
        let generation = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        *self.reader.get_mut() = Some((
            generation,
            Arc::new(Mutex::new(TcpReader {
                stream: reader,
                buffer: BytesMut::new(),
            })),
        ));
        *self.writer.get_mut() = Some((generation, Arc::new(Mutex::new(writer))));
        self.connected.store(true, Ordering::SeqCst);
        tracing::info!(addr = %self.config.addr, "TCP device connected");
        Ok(())
    }

    async fn disconnect(&self) -> Result<(), DeviceError> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.connected.store(false, Ordering::SeqCst);
        drop(self.reader.lock().await.take());
        let writer = self.writer.lock().await.take();
        if let Some((_, writer)) = writer {
            writer
                .lock()
                .await
                .shutdown()
                .await
                .map_err(DeviceError::Io)?;
        }
        tracing::info!(addr = %self.config.addr, "TCP device disconnected");
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn local_work_lifetime(&self) -> claw_api::ToolLocalWorkLifetime {
        claw_api::ToolLocalWorkLifetime::FutureOwnsWork
    }

    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            name: self.config.name.clone(),
            transport: "tcp".to_string(),
            connected: self.connected.load(Ordering::SeqCst),
            metadata: serde_json::json!({
                "addr": self.config.addr.to_string(),
            }),
        }
    }

    async fn write(&self, msg: &DeviceMessage, timeout: Duration) -> Result<(), DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        if msg.payload.len() > MAX_TCP_FRAME_BYTES {
            return Err(DeviceError::InvalidMessage(format!(
                "frame too large: {} bytes (maximum {MAX_TCP_FRAME_BYTES})",
                msg.payload.len()
            )));
        }
        let (generation, writer) = self
            .writer
            .lock()
            .await
            .as_ref()
            .cloned()
            .ok_or(DeviceError::NotConnected)?;

        // Length-prefixed framing: 4-byte big-endian length + payload
        let mut frame = BytesMut::with_capacity(4 + msg.payload.len());
        frame.put_u32(msg.payload.len() as u32);
        frame.extend_from_slice(&msg.payload);

        let mut guard = writer.lock().await;
        if !self.is_generation_current(generation) {
            return Err(DeviceError::NotConnected);
        }
        let write_result = if timeout.is_zero() {
            Err(DeviceError::TimedOut(timeout))
        } else {
            match tokio::time::timeout(timeout, guard.write_all(&frame)).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(DeviceError::WriteFailed(error.to_string())),
                Err(_) => Err(DeviceError::TimedOut(timeout)),
            }
        };
        if !self.is_generation_current(generation) {
            return Err(DeviceError::NotConnected);
        }
        if let Err(error) = write_result {
            // A cancelled or failed write may have placed only part of a frame
            // on the stream. Reject queued I/O, release the inner writer lock,
            // then drop both shared halves so no later frame can reuse it.
            drop(guard);
            drop(writer);
            self.poison_connection(generation).await;
            return Err(error);
        }

        Ok(())
    }

    async fn read(&self, timeout: Duration) -> Result<DeviceMessage, DeviceError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(DeviceError::NotConnected);
        }
        let (generation, reader) = self
            .reader
            .lock()
            .await
            .as_ref()
            .cloned()
            .ok_or(DeviceError::NotConnected)?;

        // An effectively unbounded caller timeout must not overflow Tokio's
        // instant arithmetic. `None` means wait without a local deadline; task
        // cancellation still works and generation is rechecked before return.
        let deadline = Instant::now().checked_add(timeout);
        let mut guard = reader.lock().await;
        if !self.is_generation_current(generation) {
            return Err(DeviceError::NotConnected);
        }
        loop {
            if !self.is_generation_current(generation) {
                return Err(DeviceError::NotConnected);
            }
            if guard.buffer.len() >= 4 {
                // The length guard above proves the header slice is exactly four
                // bytes; keep the conversion fallible so a transport framing
                // bug can never become a panic inside the read path.
                let Ok(header) = <[u8; 4]>::try_from(&guard.buffer[..4]) else {
                    let error =
                        DeviceError::InvalidMessage("incomplete frame length header".to_string());
                    drop(guard);
                    drop(reader);
                    self.poison_connection(generation).await;
                    return Err(error);
                };
                let len = u32::from_be_bytes(header) as usize;
                if len > MAX_TCP_FRAME_BYTES {
                    let error = DeviceError::InvalidMessage(format!(
                        "frame too large: {len} bytes (maximum {MAX_TCP_FRAME_BYTES})"
                    ));
                    drop(guard);
                    drop(reader);
                    self.poison_connection(generation).await;
                    return Err(error);
                }
                if guard.buffer.len() >= 4 + len {
                    if !self.is_generation_current(generation) {
                        return Err(DeviceError::NotConnected);
                    }
                    guard.buffer.advance(4);
                    return Ok(DeviceMessage::rx(guard.buffer.split_to(len).to_vec()));
                }
            }

            let read_result = {
                let TcpReader { stream, buffer } = &mut *guard;
                if let Some(deadline) = deadline {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(DeviceError::TimedOut(timeout));
                    }
                    match tokio::time::timeout(remaining, stream.read_buf(buffer)).await {
                        Err(_) => Err(DeviceError::TimedOut(timeout)),
                        Ok(Ok(read)) => Ok(read),
                        Ok(Err(error)) => Err(DeviceError::ReadFailed(error.to_string())),
                    }
                } else {
                    stream
                        .read_buf(buffer)
                        .await
                        .map_err(|error| DeviceError::ReadFailed(error.to_string()))
                }
            };
            if !self.is_generation_current(generation) {
                return Err(DeviceError::NotConnected);
            }
            let read = match read_result {
                Ok(read) => read,
                Err(DeviceError::TimedOut(_)) => return Err(DeviceError::TimedOut(timeout)),
                Err(error) => {
                    drop(guard);
                    drop(reader);
                    self.poison_connection(generation).await;
                    return Err(error);
                }
            };
            if read == 0 {
                let error = DeviceError::ReadFailed("connection closed".to_string());
                drop(guard);
                drop(reader);
                self.poison_connection(generation).await;
                return Err(error);
            }
        }
    }
}
