//! Single-instance coordination for the native GUI.
//!
//! A second launch focuses the existing window instead of assembling a second
//! runtime that would compete for the same config root and diagnostic logs.
//! The primary instance binds a loopback control port; a second instance dials
//! that port to request a wake and exits. The OS releases the bound socket
//! when the owning process exits, so a crashed primary does not hold the slot.
//! No extra dependency and no unsafe code.
//!
//! # State machine
//!
//! The slot is a fixed loopback port; no on-disk lock or address file is
//! written, so there is no stale file left to overwrite. The only leftover a
//! crash can leave behind is an orphaned socket, which the OS releases on
//! process death and which the probe distinguishes from a live holder.
//!
//! States and transitions:
//!
//! - **Free** — the port is bindable. `bind` succeeds.
//! - **Primary** — `bind` succeeds; the listener is held for the process
//!   lifetime and a background worker dials the wake signal into `notify`.
//! - **Secondary** — `bind` reports `AddrInUse` and a probe connect to the
//!   loopback address succeeds: a live primary owns the slot. This instance
//!   signals it to focus its window and exits without starting a second
//!   runtime.
//! - **Stale holder** — `bind` reports `AddrInUse` but the probe is refused or
//!   times out: the holder is dead or the socket is orphaned. Back off briefly
//!   and retry the bind (`MAX_STALE_RETRIES` times). A successful retry enters
//!   **Primary**; if every retry fails, the underlying IO error is returned
//!   for the caller to persist and exit 1 with. This branch never silently
//!   exits as a false secondary.
//! - **Death / crash** — killing or crashing the primary releases the socket
//!   through the OS; the next launch binds the free port and opens the window
//!   normally, as a unique instance.
//!
//! The split is kept in testable pieces: `probe_live_primary` answers whether a
//! reachable holder exists, `signal_existing_primary` delivers the wake, and
//! `acquire_on_port` drives the transitions above.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::sync::Notify;

/// Loopback control port for the single-instance slot.
const CONTROL_PORT: u16 = 51737;
/// Stale-holder bind retries before giving up with an explicit IO error.
const MAX_STALE_RETRIES: u32 = 3;
/// Backoff between stale-holder bind retries.
const STALE_RETRY_BACKOFF: Duration = Duration::from_millis(120);
/// Non-blocking accept poll interval.
const ACCEPT_POLL: Duration = Duration::from_millis(50);
/// Connection timeout when probing for a live primary.
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);
const WAKE_PAYLOAD: &[u8] = b"wake";

/// Guard returned by [`acquire`]. Dropping it closes the control socket.
pub struct InstanceLock {
    state: LockState,
    listener: Option<TcpListener>,
    stop: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
}

enum LockState {
    /// This process owns the instance; `notify` wakes the GPUI thread.
    Primary { notify: Arc<Notify> },
    /// Another reachable instance already owns the single instance.
    Secondary,
}

impl InstanceLock {
    /// True when another reachable instance already owns the single instance.
    pub fn is_secondary(&self) -> bool {
        matches!(self.state, LockState::Secondary)
    }

    /// Wake signal for the primary instance's GPUI thread.
    pub fn notify(&self) -> Option<Arc<Notify>> {
        match &self.state {
            LockState::Primary { notify } => Some(Arc::clone(notify)),
            LockState::Secondary => None,
        }
    }

    /// Loopback port this primary is bound to; `None` for a secondary.
    #[cfg(test)]
    pub fn local_port(&self) -> Option<u16> {
        self.listener
            .as_ref()
            .and_then(|listener| listener.local_addr().ok())
            .map(|address| address.port())
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.store(true, Ordering::Relaxed);
        }
        self.listener.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Acquire the single-instance slot on the shared loopback control port.
pub fn acquire() -> std::io::Result<InstanceLock> {
    acquire_on_port(CONTROL_PORT)
}

fn acquire_on_port(port: u16) -> std::io::Result<InstanceLock> {
    let mut stale_retries = 0;
    loop {
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                let accept_listener = listener.try_clone()?;
                let stop = Arc::new(AtomicBool::new(false));
                let thread_stop = Arc::clone(&stop);
                let notify = Arc::new(Notify::new());
                let listener_notify = Arc::clone(&notify);
                let worker = thread::spawn(move || {
                    while !thread_stop.load(Ordering::Relaxed) {
                        match accept_listener.accept() {
                            Ok((mut stream, _)) => {
                                let mut received = Vec::new();
                                let _ = stream.read_to_end(&mut received);
                                let _ = stream.write_all(WAKE_PAYLOAD);
                                listener_notify.notify_one();
                            }
                            Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(ACCEPT_POLL);
                            }
                            Err(_) => break,
                        }
                    }
                });
                return Ok(InstanceLock {
                    state: LockState::Primary { notify },
                    listener: Some(listener),
                    stop: Some(stop),
                    worker: Some(worker),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                if probe_live_primary(port) {
                    signal_existing_primary(port);
                    return Ok(InstanceLock {
                        state: LockState::Secondary,
                        listener: None,
                        stop: None,
                        worker: None,
                    });
                }
                stale_retries += 1;
                if stale_retries >= MAX_STALE_RETRIES {
                    return Err(error);
                }
                thread::sleep(STALE_RETRY_BACKOFF);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Returns true when a reachable primary is listening on the loopback port.
fn probe_live_primary(port: u16) -> bool {
    let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).is_ok()
}

fn signal_existing_primary(port: u16) {
    if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
        let _ = stream.write_all(WAKE_PAYLOAD);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_signals_the_existing_primary() {
        let primary = acquire_on_port(0).expect("primary acquires the slot");
        let port = primary.local_port().expect("primary bound a loopback port");
        assert!(!primary.is_secondary());
        assert!(primary.notify().is_some());

        let secondary = acquire_on_port(port).expect("secondary resolves against the primary");
        assert!(secondary.is_secondary());
        assert!(secondary.notify().is_none());

        drop(secondary);
        drop(primary);
    }

    #[test]
    fn freed_slot_can_be_reacquired() {
        let first = acquire_on_port(0).expect("first instance acquires the slot");
        let port = first.local_port().expect("first bound a loopback port");
        drop(first);

        let second = acquire_on_port(port).expect("slot is reusable after release");
        assert!(!second.is_secondary());
        assert!(second.notify().is_some());
        drop(second);
    }

    #[test]
    fn unreachable_port_is_not_mistaken_for_a_live_primary() {
        // Bind an ephemeral port only to drop it, leaving a free address that
        // nothing listens on. The acquire must claim it as primary instead of
        // treating an unreachable address as a running instance.
        let probe = TcpListener::bind(("127.0.0.1", 0)).expect("ephemeral probe binds");
        let port = probe.local_addr().expect("probe address").port();
        drop(probe);

        let lock = acquire_on_port(port).expect("binds the free port as primary");
        assert!(!lock.is_secondary());
        assert!(lock.notify().is_some());
        drop(lock);
    }
}
