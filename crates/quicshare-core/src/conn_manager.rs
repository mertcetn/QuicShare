use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use iroh::endpoint::Connection;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::discovery::{DiscoveryEvent, resolve_paired_peer};
use crate::identity::DeviceId;
use crate::store::PairedDeviceStore;
use crate::transport::{QuicShareEndpoint, device_id_from_endpoint_id};

const EVENT_CHANNEL_CAPACITY: usize = 64;

/// Exponential backoff policy used when reconnecting to discovered paired peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffPolicy {
    pub initial: Duration,
    pub max: Duration,
    pub multiplier: u32,
}

impl Default for BackoffPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(30),
            multiplier: 2,
        }
    }
}

impl BackoffPolicy {
    /// Computes the delay for zero-based `attempt`, saturating safely at `self.max`.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        if self.multiplier <= 1 || attempt == 0 {
            return self.initial.min(self.max);
        }
        let mut delay = self.initial;
        for _ in 0..attempt {
            delay = delay.saturating_mul(self.multiplier);
            if delay >= self.max {
                return self.max;
            }
        }
        delay.min(self.max)
    }
}

/// Direction of an established peer connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionDirection {
    Incoming,
    Outgoing,
}

/// Lifecycle events emitted by `ConnectionManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionEvent {
    PeerDiscovered {
        device_id: DeviceId,
        addrs: Vec<SocketAddr>,
    },
    Connected {
        device_id: DeviceId,
        direction: ConnectionDirection,
    },
    Disconnected {
        device_id: DeviceId,
    },
}

/// Coordinates discovery events, incoming connections, and per-peer reconnect backoff.
pub struct ConnectionManager<S> {
    endpoint: Arc<QuicShareEndpoint>,
    store: Arc<S>,
    backoff: BackoffPolicy,
    connections: Arc<RwLock<HashMap<DeviceId, Connection>>>,
    known_addrs: Arc<RwLock<HashMap<DeviceId, Vec<SocketAddr>>>>,
    active_dialers: Arc<Mutex<HashSet<DeviceId>>>,
    events_tx: broadcast::Sender<ConnectionEvent>,
}

impl<S: PairedDeviceStore + Send + Sync + 'static> ConnectionManager<S> {
    pub fn new(endpoint: Arc<QuicShareEndpoint>, store: Arc<S>, backoff: BackoffPolicy) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            endpoint,
            store,
            backoff,
            connections: Arc::new(RwLock::new(HashMap::new())),
            known_addrs: Arc::new(RwLock::new(HashMap::new())),
            active_dialers: Arc::new(Mutex::new(HashSet::new())),
            events_tx,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ConnectionEvent> {
        self.events_tx.subscribe()
    }

    pub fn get_connection(&self, peer_id: &DeviceId) -> Option<Connection> {
        self.connections
            .read()
            .ok()
            .and_then(|map| map.get(peer_id).cloned())
    }

    pub fn connected_peers(&self) -> Vec<DeviceId> {
        self.connections
            .read()
            .map(|map| map.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Starts event-driven accept and discovery loops and returns a shutdown handle.
    pub fn start(
        &self,
        mut discovery_rx: mpsc::Receiver<DiscoveryEvent>,
    ) -> ConnectionManagerHandle {
        let (shutdown_tx, mut accept_shutdown) = watch::channel(false);
        let mut discovery_shutdown = shutdown_tx.subscribe();

        let accept_task = {
            let endpoint = Arc::clone(&self.endpoint);
            let store = Arc::clone(&self.store);
            let connections = Arc::clone(&self.connections);
            let known_addrs = Arc::clone(&self.known_addrs);
            let active_dialers = Arc::clone(&self.active_dialers);
            let events_tx = self.events_tx.clone();
            let backoff = self.backoff;
            let base_shutdown = shutdown_tx.clone();

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = accept_shutdown.changed() => {
                            if changed.is_err() || *accept_shutdown.borrow() {
                                break;
                            }
                        }
                        res = endpoint.accept_connection() => {
                            let conn = match res {
                                Ok(Some(c)) => c,
                                Ok(None) => break,
                                Err(err) => {
                                    tracing::debug!(error = %err, "accept loop stopped");
                                    break;
                                }
                            };
                            let Ok(peer_id) = device_id_from_endpoint_id(conn.remote_id()) else {
                                continue;
                            };

                            if let Ok(mut map) = connections.write() {
                                map.insert(peer_id, conn.clone());
                            }
                            let _ = events_tx.send(ConnectionEvent::Connected {
                                device_id: peer_id,
                                direction: ConnectionDirection::Incoming,
                            });

                            let watch_connections = Arc::clone(&connections);
                            let watch_events = events_tx.clone();
                            let watch_endpoint = Arc::clone(&endpoint);
                            let watch_store = Arc::clone(&store);
                            let watch_addrs = Arc::clone(&known_addrs);
                            let watch_dialers = Arc::clone(&active_dialers);
                            let watch_shutdown = base_shutdown.subscribe();

                            tokio::spawn(async move {
                                let _reason = conn.closed().await;
                                let removed = watch_connections
                                    .write()
                                    .ok()
                                    .map(|mut map| {
                                        if map.get(&peer_id).is_some_and(|c| c.stable_id() == conn.stable_id()) {
                                            map.remove(&peer_id).is_some()
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false);
                                if removed {
                                    let _ = watch_events.send(ConnectionEvent::Disconnected {
                                        device_id: peer_id,
                                    });
                                    if !*watch_shutdown.borrow() {
                                        maybe_spawn_dialer(
                                            peer_id,
                                            watch_endpoint,
                                            watch_store,
                                            watch_connections,
                                            watch_addrs,
                                            watch_dialers,
                                            watch_events,
                                            backoff,
                                            watch_shutdown,
                                        );
                                    }
                                }
                            });
                        }
                    }
                }
            })
        };

        let discovery_task = {
            let endpoint = Arc::clone(&self.endpoint);
            let store = Arc::clone(&self.store);
            let connections = Arc::clone(&self.connections);
            let known_addrs = Arc::clone(&self.known_addrs);
            let active_dialers = Arc::clone(&self.active_dialers);
            let events_tx = self.events_tx.clone();
            let backoff = self.backoff;
            let base_shutdown = shutdown_tx.clone();

            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = discovery_shutdown.changed() => {
                            if changed.is_err() || *discovery_shutdown.borrow() {
                                break;
                            }
                        }
                        maybe_event = discovery_rx.recv() => {
                            let Some(event) = maybe_event else {
                                break;
                            };
                            match event {
                                DiscoveryEvent::PeerDiscovered(peer) => {
                                    let resolved = match resolve_paired_peer(&*store, &peer.device_id_hash) {
                                        Ok(Some(device)) => device,
                                        Ok(None) => continue,
                                        Err(err) => {
                                            tracing::warn!(error = %err, "failed to resolve discovered peer against store");
                                            continue;
                                        }
                                    };
                                    let peer_id = resolved.device_id;
                                    if let Ok(mut map) = known_addrs.write() {
                                        map.insert(peer_id, peer.addresses.clone());
                                    }
                                    let _ = events_tx.send(ConnectionEvent::PeerDiscovered {
                                        device_id: peer_id,
                                        addrs: peer.addresses,
                                    });
                                    maybe_spawn_dialer(
                                        peer_id,
                                        Arc::clone(&endpoint),
                                        Arc::clone(&store),
                                        Arc::clone(&connections),
                                        Arc::clone(&known_addrs),
                                        Arc::clone(&active_dialers),
                                        events_tx.clone(),
                                        backoff,
                                        base_shutdown.subscribe(),
                                    );
                                }
                                DiscoveryEvent::PeerRemoved { instance_fullname } => {
                                    tracing::debug!(instance = %instance_fullname, "mDNS peer removed");
                                }
                            }
                        }
                    }
                }
            })
        };

        ConnectionManagerHandle {
            shutdown_tx,
            endpoint: Arc::clone(&self.endpoint),
            accept_task,
            discovery_task,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn maybe_spawn_dialer<S: PairedDeviceStore + Send + Sync + 'static>(
    peer_id: DeviceId,
    endpoint: Arc<QuicShareEndpoint>,
    store: Arc<S>,
    connections: Arc<RwLock<HashMap<DeviceId, Connection>>>,
    known_addrs: Arc<RwLock<HashMap<DeviceId, Vec<SocketAddr>>>>,
    active_dialers: Arc<Mutex<HashSet<DeviceId>>>,
    events_tx: broadcast::Sender<ConnectionEvent>,
    backoff: BackoffPolicy,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let already_connected = connections
        .read()
        .map(|map| map.contains_key(&peer_id))
        .unwrap_or(false);
    if already_connected {
        return;
    }
    let has_addrs = known_addrs
        .read()
        .map(|map| map.get(&peer_id).is_some_and(|a| !a.is_empty()))
        .unwrap_or(false);
    if !has_addrs {
        return;
    }

    let inserted = active_dialers
        .lock()
        .map(|mut set| set.insert(peer_id))
        .unwrap_or(false);
    if !inserted {
        return;
    }

    tokio::spawn(async move {
        let mut attempt: u32 = 0;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            if !matches!(store.contains(&peer_id), Ok(true)) {
                break;
            }
            let already_open = connections
                .read()
                .map(|map| map.contains_key(&peer_id))
                .unwrap_or(false);
            if already_open {
                break;
            }

            let addrs = known_addrs
                .read()
                .ok()
                .and_then(|map| map.get(&peer_id).cloned())
                .unwrap_or_default();
            if addrs.is_empty() {
                break;
            }

            let connect_result = tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = endpoint.connect(&peer_id, &addrs) => res,
            };

            match connect_result {
                Ok(conn) => {
                    attempt = 0;
                    let inserted_conn = connections
                        .write()
                        .map(|mut map| {
                            if let std::collections::hash_map::Entry::Vacant(e) = map.entry(peer_id)
                            {
                                e.insert(conn.clone());
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if !inserted_conn {
                        break;
                    }

                    let _ = events_tx.send(ConnectionEvent::Connected {
                        device_id: peer_id,
                        direction: ConnectionDirection::Outgoing,
                    });

                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _reason = conn.closed() => {
                            let removed = connections
                                .write()
                                .ok()
                                .map(|mut map| {
                                    if map.get(&peer_id).is_some_and(|c| c.stable_id() == conn.stable_id()) {
                                        map.remove(&peer_id).is_some()
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(false);
                            if removed {
                                let _ = events_tx.send(ConnectionEvent::Disconnected {
                                    device_id: peer_id,
                                });
                            }
                        }
                    }

                    // Apply initial backoff after disconnect before reconnecting.
                    let delay = backoff.delay_for_attempt(attempt);
                    attempt = attempt.saturating_add(1);
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                Err(err) => {
                    tracing::debug!(peer = %peer_id.short_id(), attempt, error = %err, "peer connect failed; backing off");
                    let delay = backoff.delay_for_attempt(attempt);
                    attempt = attempt.saturating_add(1);
                    tokio::select! {
                        changed = shutdown_rx.changed() => {
                            if changed.is_err() || *shutdown_rx.borrow() {
                                break;
                            }
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }

        if let Ok(mut set) = active_dialers.lock() {
            set.remove(&peer_id);
        }
    });
}

/// Handle controlling the lifetime of a running `ConnectionManager`.
pub struct ConnectionManagerHandle {
    shutdown_tx: watch::Sender<bool>,
    endpoint: Arc<QuicShareEndpoint>,
    accept_task: JoinHandle<()>,
    discovery_task: JoinHandle<()>,
}

impl ConnectionManagerHandle {
    /// Signals shutdown, closes the transport endpoint, and awaits background tasks.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        self.endpoint.close().await;
        let _ = self.accept_task.await;
        let _ = self.discovery_task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_policy_scales_and_caps_without_overflow() {
        let policy = BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(500),
            multiplier: 2,
        };
        assert_eq!(policy.delay_for_attempt(0), Duration::from_millis(100));
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(200));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(400));
        assert_eq!(policy.delay_for_attempt(3), Duration::from_millis(500));
        assert_eq!(policy.delay_for_attempt(100), Duration::from_millis(500));
    }
}
