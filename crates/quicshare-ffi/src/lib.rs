use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use quicshare_core::{
    BackoffPolicy, ClipboardPayload, ClipboardSettingsStore, Connection, ConnectionEvent,
    ConnectionManager, ConnectionManagerHandle, ControlMessage, DeviceId, DeviceIdentity,
    FileClipboardSettingsStore, FileCollisionPolicy, FileKeyStore, FilePairedDeviceStore,
    MIME_TEXT_PLAIN, MdnsDiscovery, PairedDeviceStore, PairingCode, PairingConfig,
    PairingOfferServer, ProtocolLimits, QuicShareEndpoint, StreamFileSource, TransferReceiver,
    TransportConfig, cancel_channel, join_over_tcp, read_control_message, send_clipboard_update,
    send_stream_sources, validate_device_name, write_control_message,
};
use tokio::sync::{mpsc, oneshot, watch};

uniffi::setup_scaffolding!();

const OFFER_DECISION_TIMEOUT: Duration = Duration::from_secs(120);
const PAIRING_CODE_TTL: Duration = Duration::from_secs(120);

/// Returns the underlying `quicshare-core` version exposed through FFI.
#[uniffi::export]
pub fn core_version() -> String {
    quicshare_core::version().to_owned()
}

/// Typed error surface exposed to Kotlin over UniFFI.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("invalid argument: {reason}")]
    InvalidArgument { reason: String },
    #[error("storage error: {reason}")]
    Storage { reason: String },
    #[error("pairing error: {reason}")]
    Pairing { reason: String },
    #[error("network error: {reason}")]
    Network { reason: String },
    #[error("transfer error: {reason}")]
    Transfer { reason: String },
    #[error("not listening")]
    NotListening,
    #[error("not found: {reason}")]
    NotFound { reason: String },
}

/// Metadata for a paired peer device.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDeviceInfo {
    pub device_id: String,
    pub short_id: String,
    pub device_name: String,
    pub paired_at_unix: u64,
    pub auto_accept: bool,
    pub clipboard_sync: bool,
    pub connected: bool,
    pub discovered: bool,
}

/// Active SPAKE2 pairing offer shown to the user.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPairingOffer {
    pub code: String,
    pub addresses: Vec<String>,
    pub port: u16,
    pub expires_in_secs: u64,
}

/// Single file entry inside an incoming transfer offer.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiOfferFile {
    pub name: String,
    pub size: u64,
}

/// Incoming transfer offer awaiting user accept/reject decision.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiIncomingOffer {
    pub transfer_id: String,
    pub peer_id: String,
    pub peer_name: String,
    pub files: Vec<FfiOfferFile>,
    pub total_bytes: u64,
}

/// Progress or completion update for a transfer.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiTransferProgress {
    pub transfer_id: String,
    pub direction: String,
    pub peer_id: String,
    pub peer_name: String,
    pub status: String,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
}

/// Incoming clipboard payload forwarded to Android's `ClipboardManager`.
#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiClipboardItem {
    pub mime: String,
    pub text: Option<String>,
    pub png_base64: Option<String>,
}

/// Streaming input item provided by Kotlin (e.g. wrapping an Android `content://` URI).
#[derive(uniffi::Record)]
pub struct FfiSendItem {
    pub name: String,
    pub size: u64,
    pub source: Arc<dyn AndroidContentSource>,
}

/// Foreign callback interface streaming bytes from Android `ContentResolver` in bounded chunks.
#[uniffi::export(with_foreign)]
pub trait AndroidContentSource: Send + Sync {
    fn read_chunk(&self, max_bytes: u32) -> Result<Vec<u8>, FfiError>;
    fn reset(&self) -> Result<(), FfiError>;
}

/// Foreign listener notified on state, incoming offer, progress, and clipboard events.
#[uniffi::export(with_foreign)]
pub trait QuicShareEventListener: Send + Sync {
    fn on_devices_changed(&self);
    fn on_incoming_offer(&self, offer: FfiIncomingOffer);
    fn on_transfer_progress(&self, progress: FfiTransferProgress);
    fn on_clipboard_received(&self, item: FfiClipboardItem);
}

struct ContentSourceAdapter {
    name: String,
    size: u64,
    inner: Arc<dyn AndroidContentSource>,
}

impl StreamFileSource for ContentSourceAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn read_chunk(&self, max_bytes: usize) -> std::io::Result<Vec<u8>> {
        let max_u32 = u32::try_from(max_bytes).unwrap_or(u32::MAX);
        self.inner
            .read_chunk(max_u32)
            .map_err(|e| std::io::Error::other(e.to_string()))
    }

    fn reset(&self) -> std::io::Result<()> {
        self.inner
            .reset()
            .map_err(|e| std::io::Error::other(e.to_string()))
    }
}

struct ListeningRuntime {
    endpoint: Arc<QuicShareEndpoint>,
    conn_manager: Arc<ConnectionManager<FilePairedDeviceStore>>,
    conn_mgr_handle: Option<ConnectionManagerHandle>,
    mdns: Option<(MdnsDiscovery, String)>,
    listen_port: u16,
    stop_tx: watch::Sender<bool>,
}

struct ActivePairing {
    server: Arc<tokio::sync::Mutex<Option<PairingOfferServer>>>,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct NodeState {
    device_name: String,
    download_dir: PathBuf,
    relay_url: Option<String>,
    connected_peers: HashSet<DeviceId>,
    discovered_peers: HashMap<DeviceId, Vec<SocketAddr>>,
    pending_offers: HashMap<String, oneshot::Sender<bool>>,
    active_pairing: Option<ActivePairing>,
    listening: Option<ListeningRuntime>,
    clipboard_seq: u64,
}

/// Main FFI entry point managing identity, pairing, on-demand listening, and streaming transfers.
///
/// By default **no** network listener or background thread runs until `start_listening()` is
/// explicitly called, keeping overnight idle battery drain negligible.
#[derive(uniffi::Object)]
pub struct QuicShareNode {
    runtime: Arc<tokio::runtime::Runtime>,
    identity: Arc<DeviceIdentity>,
    device_store: Arc<FilePairedDeviceStore>,
    clipboard_settings: Arc<FileClipboardSettingsStore>,
    limits: ProtocolLimits,
    state: RwLock<NodeState>,
    listener: Mutex<Option<Arc<dyn QuicShareEventListener>>>,
}

#[uniffi::export]
impl QuicShareNode {
    #[uniffi::constructor]
    pub fn new(
        data_dir: String,
        download_dir: String,
        device_name: String,
        relay_url: Option<String>,
    ) -> Result<Arc<Self>, FfiError> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("warn"))
            .try_init();

        let valid_name =
            validate_device_name(&device_name).map_err(|e| FfiError::InvalidArgument {
                reason: e.to_string(),
            })?;
        let data_path = PathBuf::from(&data_dir);
        let dl_path = PathBuf::from(&download_dir);
        std::fs::create_dir_all(&data_path).map_err(|e| FfiError::Storage {
            reason: format!("create data_dir: {e}"),
        })?;
        std::fs::create_dir_all(&dl_path).map_err(|e| FfiError::Storage {
            reason: format!("create download_dir: {e}"),
        })?;

        let key_store = FileKeyStore::new(data_path.join("identity.key"));
        let identity = Arc::new(DeviceIdentity::load_or_generate(&key_store).map_err(|e| {
            FfiError::Storage {
                reason: e.to_string(),
            }
        })?);
        let device_store = Arc::new(FilePairedDeviceStore::new(data_path.join("devices.cbor")));
        let clipboard_settings = Arc::new(FileClipboardSettingsStore::new(
            data_path.join("clipboard.cbor"),
        ));

        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|e| FfiError::Network {
                    reason: format!("tokio runtime: {e}"),
                })?,
        );

        let cleaned_relay = relay_url.filter(|s| !s.trim().is_empty());

        Ok(Arc::new(Self {
            runtime,
            identity,
            device_store,
            clipboard_settings,
            limits: ProtocolLimits::default(),
            state: RwLock::new(NodeState {
                device_name: valid_name,
                download_dir: dl_path,
                relay_url: cleaned_relay,
                ..NodeState::default()
            }),
            listener: Mutex::new(None),
        }))
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn QuicShareEventListener>>) {
        if let Ok(mut guard) = self.listener.lock() {
            *guard = listener;
        }
    }

    pub fn local_device_id(&self) -> String {
        self.identity.device_id().to_hex()
    }

    pub fn local_short_id(&self) -> String {
        self.identity.device_id().short_id()
    }

    pub fn is_listening(&self) -> bool {
        self.state
            .read()
            .ok()
            .is_some_and(|s| s.listening.is_some())
    }

    pub fn listen_port(&self) -> Option<u16> {
        self.state
            .read()
            .ok()
            .and_then(|s| s.listening.as_ref().map(|l| l.listen_port))
    }

    pub fn update_device_name(&self, name: String) -> Result<(), FfiError> {
        let valid = validate_device_name(&name).map_err(|e| FfiError::InvalidArgument {
            reason: e.to_string(),
        })?;
        if let Ok(mut state) = self.state.write() {
            state.device_name = valid;
        }
        Ok(())
    }

    pub fn update_download_dir(&self, dir: String) -> Result<(), FfiError> {
        let path = PathBuf::from(dir);
        std::fs::create_dir_all(&path).map_err(|e| FfiError::Storage {
            reason: format!("create download_dir: {e}"),
        })?;
        if let Ok(mut state) = self.state.write() {
            state.download_dir = path;
        }
        Ok(())
    }

    pub fn list_devices(&self) -> Result<Vec<FfiDeviceInfo>, FfiError> {
        let devices = self.device_store.list().map_err(|e| FfiError::Storage {
            reason: e.to_string(),
        })?;
        let state = self.state.read().ok();
        Ok(devices
            .into_iter()
            .map(|d| FfiDeviceInfo {
                device_id: d.device_id.to_hex(),
                short_id: d.device_id.short_id(),
                device_name: d.device_name,
                paired_at_unix: d.paired_at_unix,
                auto_accept: d.auto_accept,
                clipboard_sync: d.clipboard_sync,
                connected: state
                    .as_ref()
                    .is_some_and(|s| s.connected_peers.contains(&d.device_id)),
                discovered: state
                    .as_ref()
                    .is_some_and(|s| s.discovered_peers.contains_key(&d.device_id)),
            })
            .collect())
    }

    pub fn remove_device(&self, device_id: String) -> Result<bool, FfiError> {
        let id = parse_device_id(&device_id)?;
        let removed = self
            .device_store
            .remove(&id)
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?;
        if let Ok(mut state) = self.state.write() {
            state.connected_peers.remove(&id);
            state.discovered_peers.remove(&id);
            if let Some(ref listen) = state.listening
                && let Some(conn) = listen.conn_manager.get_connection(&id)
            {
                conn.close(0u32.into(), b"unpaired");
            }
        }
        self.emit_devices_changed();
        Ok(removed)
    }

    pub fn set_device_auto_accept(&self, device_id: String, enabled: bool) -> Result<(), FfiError> {
        let id = parse_device_id(&device_id)?;
        let found = self
            .device_store
            .set_auto_accept(&id, enabled)
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?;
        if !found {
            return Err(FfiError::NotFound {
                reason: "paired device not found".into(),
            });
        }
        self.emit_devices_changed();
        Ok(())
    }

    pub fn set_device_clipboard_sync(
        &self,
        device_id: String,
        enabled: bool,
    ) -> Result<(), FfiError> {
        let id = parse_device_id(&device_id)?;
        let found = self
            .device_store
            .set_clipboard_sync(&id, enabled)
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?;
        if !found {
            return Err(FfiError::NotFound {
                reason: "paired device not found".into(),
            });
        }
        self.emit_devices_changed();
        Ok(())
    }

    pub fn is_global_clipboard_paused(&self) -> bool {
        self.clipboard_settings
            .load()
            .map(|s| s.global_paused)
            .unwrap_or(false)
    }

    pub fn set_global_clipboard_paused(&self, paused: bool) -> Result<(), FfiError> {
        let mut settings = self
            .clipboard_settings
            .load()
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?;
        settings.global_paused = paused;
        self.clipboard_settings
            .save(&settings)
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })
    }

    /// Starts the QUIC endpoint, mDNS discovery, and connection manager on demand.
    pub fn start_listening(self: &Arc<Self>) -> Result<u16, FfiError> {
        if let Some(port) = self.listen_port() {
            return Ok(port);
        }

        let relay_url = self.state.read().ok().and_then(|s| s.relay_url.clone());
        let identity = Arc::clone(&self.identity);
        let store = Arc::clone(&self.device_store);

        let (endpoint, listen_port, mdns, discovery_rx) = self.runtime.block_on(async move {
            let cfg = TransportConfig {
                bind_addr_v4: None,
                bind_addr_v6: None,
                relay_url,
            };
            let endpoint = Arc::new(
                QuicShareEndpoint::bind(&identity, Arc::clone(&store), cfg)
                    .await
                    .map_err(|e| FfiError::Network {
                        reason: e.to_string(),
                    })?,
            );
            let listen_port = endpoint.local_port().unwrap_or(0);

            let (mdns, rx) = match MdnsDiscovery::new() {
                Ok(daemon) => {
                    let adv = daemon
                        .advertise(&identity.device_id(), listen_port, &[])
                        .ok();
                    let rx = daemon.browse(&identity.device_id()).ok();
                    match (adv, rx) {
                        (Some(fullname), Some(rx)) => (Some((daemon, fullname)), Some(rx)),
                        (_, rx) => {
                            let _ = daemon.shutdown();
                            (None, rx)
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "mDNS unavailable on Android");
                    (None, None)
                }
            };
            let rx = rx.unwrap_or_else(|| {
                let (_tx, rx) = mpsc::channel(1);
                rx
            });
            Ok::<_, FfiError>((endpoint, listen_port, mdns, rx))
        })?;

        let _enter = self.runtime.enter();
        let conn_manager = Arc::new(ConnectionManager::new(
            Arc::clone(&endpoint),
            Arc::clone(&self.device_store),
            BackoffPolicy::default(),
        ));
        let mut events_rx = conn_manager.subscribe();
        let conn_mgr_handle = conn_manager.start(discovery_rx);
        let (stop_tx, mut stop_rx) = watch::channel(false);

        if let Ok(mut state) = self.state.write() {
            state.listening = Some(ListeningRuntime {
                endpoint: Arc::clone(&endpoint),
                conn_manager: Arc::clone(&conn_manager),
                conn_mgr_handle: Some(conn_mgr_handle),
                mdns,
                listen_port,
                stop_tx,
            });
        }

        let node = Arc::clone(self);
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    event = events_rx.recv() => {
                        match event {
                            Ok(ConnectionEvent::PeerDiscovered { device_id, addrs }) => {
                                if let Ok(mut st) = node.state.write() {
                                    st.discovered_peers.insert(device_id, addrs);
                                }
                                node.emit_devices_changed();
                            }
                            Ok(ConnectionEvent::Connected { device_id, .. }) => {
                                if let Ok(mut st) = node.state.write() {
                                    st.connected_peers.insert(device_id);
                                }
                                if let Some(conn) = conn_manager.get_connection(&device_id) {
                                    let reader_node = Arc::clone(&node);
                                    tokio::spawn(async move {
                                        reader_node.serve_connection(device_id, conn).await;
                                    });
                                }
                                node.emit_devices_changed();
                            }
                            Ok(ConnectionEvent::Disconnected { device_id }) => {
                                if let Ok(mut st) = node.state.write() {
                                    st.connected_peers.remove(&device_id);
                                }
                                node.emit_devices_changed();
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                node.emit_devices_changed();
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        });

        self.emit_devices_changed();
        Ok(listen_port)
    }

    /// Stops listening and tears down sockets + mDNS to return to zero idle battery drain.
    pub fn stop_listening(&self) {
        let taken = self.state.write().ok().and_then(|mut s| {
            s.connected_peers.clear();
            for (_, tx) in s.pending_offers.drain() {
                let _ = tx.send(false);
            }
            s.listening.take()
        });
        if let Some(mut runtime_state) = taken {
            let _ = runtime_state.stop_tx.send(true);
            let conn_mgr_handle = runtime_state.conn_mgr_handle.take();
            let endpoint = runtime_state.endpoint;
            let mdns = runtime_state.mdns.take();
            self.runtime.block_on(async move {
                if let Some(h) = conn_mgr_handle {
                    h.shutdown().await;
                }
                if let Some((daemon, fullname)) = mdns {
                    let _ = daemon.unregister(&fullname);
                    let _ = daemon.shutdown();
                }
                endpoint.close().await;
            });
            self.emit_devices_changed();
        }
    }

    /// Starts a temporary TCP SPAKE2 pairing offer server and returns its display code and LAN IP.
    pub fn start_pairing_offer(&self) -> Result<FfiPairingOffer, FfiError> {
        self.cancel_pairing_offer();
        let device_name = self
            .state
            .read()
            .map(|s| s.device_name.clone())
            .unwrap_or_else(|_| "Android".into());
        let bind_addr: SocketAddr = "0.0.0.0:0".parse().expect("valid bind");
        let cfg = PairingConfig {
            code_ttl: PAIRING_CODE_TTL,
            ..PairingConfig::default()
        };

        let (server, code, port) = self.runtime.block_on(async move {
            let srv = PairingOfferServer::bind(bind_addr, &device_name, cfg)
                .await
                .map_err(|e| FfiError::Pairing {
                    reason: e.to_string(),
                })?;
            let code = srv.display_code().map_err(|e| FfiError::Pairing {
                reason: e.to_string(),
            })?;
            let port = srv
                .local_addr()
                .map_err(|e| FfiError::Pairing {
                    reason: e.to_string(),
                })?
                .port();
            Ok::<_, FfiError>((srv, code, port))
        })?;

        let (cancel_tx, _) = watch::channel(false);
        if let Ok(mut state) = self.state.write() {
            state.active_pairing = Some(ActivePairing {
                server: Arc::new(tokio::sync::Mutex::new(Some(server))),
                cancel_tx,
            });
        }

        Ok(FfiPairingOffer {
            code,
            addresses: detect_lan_ipv4_addrs(port),
            port,
            expires_in_secs: PAIRING_CODE_TTL.as_secs(),
        })
    }

    /// Blocks until the active pairing offer succeeds, expires, or is cancelled.
    pub fn wait_for_pairing_offer(&self) -> Result<FfiDeviceInfo, FfiError> {
        let (server_arc, mut cancel_rx) = self
            .state
            .read()
            .ok()
            .and_then(|s| {
                s.active_pairing
                    .as_ref()
                    .map(|p| (Arc::clone(&p.server), p.cancel_tx.subscribe()))
            })
            .ok_or_else(|| FfiError::NotFound {
                reason: "no active pairing offer".into(),
            })?;

        let identity = Arc::clone(&self.identity);
        let store = Arc::clone(&self.device_store);
        let result = self.runtime.block_on(async move {
            let server = server_arc
                .lock()
                .await
                .take()
                .ok_or_else(|| FfiError::Pairing {
                    reason: "pairing offer already awaited".into(),
                })?;
            tokio::select! {
                _ = cancel_rx.changed() => Err(FfiError::Pairing { reason: "cancelled".into() }),
                res = server.accept_until_paired(&identity, &*store) => {
                    res.map_err(|e| FfiError::Pairing { reason: e.to_string() })
                }
            }
        });

        if let Ok(mut state) = self.state.write() {
            state.active_pairing = None;
        }
        let peer = result?;
        self.emit_devices_changed();
        Ok(FfiDeviceInfo {
            device_id: peer.device_id.to_hex(),
            short_id: peer.device_id.short_id(),
            device_name: peer.device_name,
            paired_at_unix: peer.paired_at_unix,
            auto_accept: peer.auto_accept,
            clipboard_sync: peer.clipboard_sync,
            connected: false,
            discovered: false,
        })
    }

    pub fn cancel_pairing_offer(&self) {
        if let Ok(mut state) = self.state.write()
            && let Some(active) = state.active_pairing.take()
        {
            let _ = active.cancel_tx.send(true);
        }
    }

    /// Joins a remote pairing offer hosted at `<ip>:<port>` with the displayed 6-digit code.
    pub fn join_pairing_offer(
        &self,
        addr: String,
        code: String,
    ) -> Result<FfiDeviceInfo, FfiError> {
        let parsed_addr: SocketAddr =
            addr.trim().parse().map_err(|_| FfiError::InvalidArgument {
                reason: "invalid address; expected ip:port".into(),
            })?;
        let parsed_code = PairingCode::parse(&code).map_err(|e| FfiError::Pairing {
            reason: e.to_string(),
        })?;
        let device_name = self
            .state
            .read()
            .map(|s| s.device_name.clone())
            .unwrap_or_else(|_| "Android".into());
        let identity = Arc::clone(&self.identity);
        let store = Arc::clone(&self.device_store);

        let peer = self.runtime.block_on(async move {
            join_over_tcp(
                parsed_addr,
                parsed_code,
                &device_name,
                PairingConfig::default(),
                &identity,
                &*store,
            )
            .await
            .map_err(|e| FfiError::Pairing {
                reason: e.to_string(),
            })
        })?;

        self.emit_devices_changed();
        Ok(FfiDeviceInfo {
            device_id: peer.device_id.to_hex(),
            short_id: peer.device_id.short_id(),
            device_name: peer.device_name,
            paired_at_unix: peer.paired_at_unix,
            auto_accept: peer.auto_accept,
            clipboard_sync: peer.clipboard_sync,
            connected: false,
            discovered: false,
        })
    }

    /// Accepts or rejects a pending incoming transfer offer.
    pub fn respond_to_offer(&self, transfer_id: String, accept: bool) -> Result<(), FfiError> {
        let tx = self
            .state
            .write()
            .ok()
            .and_then(|mut s| s.pending_offers.remove(&transfer_id));
        match tx {
            Some(sender) => {
                let _ = sender.send(accept);
                Ok(())
            }
            None => Err(FfiError::NotFound {
                reason: "offer is no longer pending".into(),
            }),
        }
    }

    /// Sends one or more streaming `content://` items to a paired peer using constant memory.
    pub fn send_content_streams(
        self: &Arc<Self>,
        device_id: String,
        items: Vec<FfiSendItem>,
        direct_addr: Option<String>,
    ) -> Result<String, FfiError> {
        if items.is_empty() {
            return Err(FfiError::InvalidArgument {
                reason: "at least one item is required".into(),
            });
        }
        let target_id = parse_device_id(&device_id)?;
        let target_device = self
            .device_store
            .get(&target_id)
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?
            .ok_or_else(|| FfiError::NotFound {
                reason: "device is not paired".into(),
            })?;

        let sources: Vec<Arc<dyn StreamFileSource>> = items
            .into_iter()
            .map(|item| {
                Arc::new(ContentSourceAdapter {
                    name: item.name,
                    size: item.size,
                    inner: item.source,
                }) as Arc<dyn StreamFileSource>
            })
            .collect();
        let total_bytes: u64 = sources.iter().map(|s| s.size()).sum();

        let (conn_opt, known_addrs, relay_url) = {
            let st = self.state.read().ok();
            let conn = st
                .as_ref()
                .and_then(|s| s.listening.as_ref())
                .and_then(|l| l.conn_manager.get_connection(&target_id));
            let addrs = st
                .as_ref()
                .and_then(|s| s.discovered_peers.get(&target_id).cloned())
                .unwrap_or_default();
            let relay = st.as_ref().and_then(|s| s.relay_url.clone());
            (conn, addrs, relay)
        };

        let explicit_addr: Option<SocketAddr> = match direct_addr {
            Some(ref raw) if !raw.trim().is_empty() => {
                Some(raw.trim().parse().map_err(|_| FfiError::InvalidArgument {
                    reason: "invalid direct_addr".into(),
                })?)
            }
            _ => None,
        };

        let node = Arc::clone(self);
        let limits = self.limits;
        let peer_name = target_device.device_name;

        self.runtime.block_on(async move {
            let mut ephemeral_ep: Option<QuicShareEndpoint> = None;
            let conn = if let Some(c) = conn_opt {
                c
            } else {
                let mut target_addrs = known_addrs;
                if let Some(a) = explicit_addr {
                    target_addrs.insert(0, a);
                }
                if target_addrs.is_empty() && relay_url.is_none() {
                    return Err(FfiError::Network {
                        reason: "peer is offline; open Receive Mode on LAN or configure a relay"
                            .into(),
                    });
                }
                let ep = QuicShareEndpoint::bind(
                    &node.identity,
                    Arc::clone(&node.device_store),
                    TransportConfig {
                        bind_addr_v4: None,
                        bind_addr_v6: None,
                        relay_url: relay_url.clone(),
                    },
                )
                .await
                .map_err(|e| FfiError::Network {
                    reason: e.to_string(),
                })?;
                if relay_url.is_some() {
                    ep.online().await;
                }
                let c = ep
                    .connect_with_relay(&target_id, &target_addrs, relay_url.as_deref())
                    .await
                    .map_err(|e| FfiError::Network {
                        reason: e.to_string(),
                    })?;
                ephemeral_ep = Some(ep);
                c
            };

            let (prog_tx, mut prog_rx) = mpsc::channel::<quicshare_core::TransferProgressEvent>(32);
            let prog_node = Arc::clone(&node);
            let prog_peer = peer_name.clone();
            let prog_task = tokio::spawn(async move {
                while let Some(ev) = prog_rx.recv().await {
                    prog_node.emit_progress(FfiTransferProgress {
                        transfer_id: ev.transfer_id.to_string(),
                        direction: "send".into(),
                        peer_id: target_id.to_hex(),
                        peer_name: prog_peer.clone(),
                        status: "active".into(),
                        bytes_transferred: ev.total_bytes_transferred,
                        total_bytes: ev.total_bytes,
                        error: None,
                    });
                }
            });

            let result =
                send_stream_sources(&conn, sources, limits, Some(prog_tx), cancel_channel().1)
                    .await;
            let _ = prog_task.await;
            if let Some(ep) = ephemeral_ep {
                conn.close(0u32.into(), b"done");
                ep.close().await;
            }

            match result {
                Ok(summary) => {
                    let tid = summary.transfer_id.to_string();
                    node.emit_progress(FfiTransferProgress {
                        transfer_id: tid.clone(),
                        direction: "send".into(),
                        peer_id: target_id.to_hex(),
                        peer_name,
                        status: "completed".into(),
                        bytes_transferred: total_bytes,
                        total_bytes,
                        error: None,
                    });
                    Ok(tid)
                }
                Err(err) => Err(FfiError::Transfer {
                    reason: err.to_string(),
                }),
            }
        })
    }

    /// Sends UTF-8 clipboard text to all connected clipboard-enabled paired devices.
    pub fn send_clipboard_text(&self, text: String) -> Result<u32, FfiError> {
        if self.is_global_clipboard_paused() {
            return Ok(0);
        }
        let settings = self
            .clipboard_settings
            .load()
            .map_err(|e| FfiError::Storage {
                reason: e.to_string(),
            })?;
        let data = text.into_bytes();
        if data.len() > settings.max_inline_bytes {
            return Err(FfiError::InvalidArgument {
                reason: "clipboard text exceeds inline limit".into(),
            });
        }

        let seq = {
            let mut st = self.state.write().map_err(|_| FfiError::Storage {
                reason: "state lock poisoned".into(),
            })?;
            st.clipboard_seq = st.clipboard_seq.saturating_add(1);
            st.clipboard_seq
        };

        let peers: Vec<(DeviceId, Connection)> = self
            .state
            .read()
            .ok()
            .and_then(|s| {
                s.listening.as_ref().map(|l| {
                    l.conn_manager
                        .connected_peers()
                        .into_iter()
                        .filter(|id| {
                            self.device_store
                                .get(id)
                                .ok()
                                .flatten()
                                .is_some_and(|d| d.clipboard_sync)
                        })
                        .filter_map(|id| l.conn_manager.get_connection(&id).map(|c| (id, c)))
                        .collect()
                })
            })
            .unwrap_or_default();

        if peers.is_empty() {
            return Ok(0);
        }

        let msg = ControlMessage::ClipboardUpdate {
            seq,
            origin_device_id: self.identity.device_id(),
            mime: MIME_TEXT_PLAIN.to_owned(),
            payload: ClipboardPayload::Inline(data),
        };
        let max_ctrl = self.limits.max_control_message_bytes;
        let sent_count = self.runtime.block_on(async move {
            let mut sent = 0u32;
            for (_, conn) in peers {
                if send_clipboard_update(&conn, &msg, max_ctrl).await.is_ok() {
                    sent += 1;
                }
            }
            sent
        });
        Ok(sent_count)
    }
}

impl QuicShareNode {
    async fn serve_connection(self: Arc<Self>, peer_id: DeviceId, conn: Connection) {
        loop {
            let (mut ctrl_send, mut ctrl_recv) = match conn.accept_bi().await {
                Ok(s) => s,
                Err(_) => break,
            };
            let msg =
                match read_control_message(&mut ctrl_recv, self.limits.max_control_message_bytes)
                    .await
                {
                    Ok(Some(m)) => m,
                    Ok(None) | Err(_) => break,
                };

            match msg {
                ControlMessage::TransferOffer { transfer_id, files } => {
                    let node = Arc::clone(&self);
                    let conn_clone = conn.clone();
                    tokio::spawn(async move {
                        let peer_rec = node.device_store.get(&peer_id).ok().flatten();
                        let peer_name = peer_rec
                            .as_ref()
                            .map(|d| d.device_name.clone())
                            .unwrap_or_else(|| peer_id.short_id());
                        let auto_accept = peer_rec.as_ref().is_some_and(|d| d.auto_accept);
                        let download_dir = node
                            .state
                            .read()
                            .map(|s| s.download_dir.clone())
                            .unwrap_or_else(|_| PathBuf::from("."));
                        let receiver = TransferReceiver::new(
                            download_dir,
                            node.limits,
                            FileCollisionPolicy::Rename,
                        );
                        let tid_str = transfer_id.to_string();
                        let offer_files: Vec<FfiOfferFile> = files
                            .iter()
                            .map(|f| FfiOfferFile {
                                name: f.name.clone(),
                                size: f.size,
                            })
                            .collect();
                        let total_bytes: u64 = files.iter().map(|f| f.size).sum();

                        let (prog_tx, mut prog_rx) =
                            mpsc::channel::<quicshare_core::TransferProgressEvent>(32);
                        let prog_node = Arc::clone(&node);
                        let prog_tid = tid_str.clone();
                        let prog_peer = peer_name.clone();
                        let prog_task = tokio::spawn(async move {
                            while let Some(ev) = prog_rx.recv().await {
                                prog_node.emit_progress(FfiTransferProgress {
                                    transfer_id: prog_tid.clone(),
                                    direction: "receive".into(),
                                    peer_id: peer_id.to_hex(),
                                    peer_name: prog_peer.clone(),
                                    status: "active".into(),
                                    bytes_transferred: ev.total_bytes_transferred,
                                    total_bytes: ev.total_bytes,
                                    error: None,
                                });
                            }
                        });

                        let confirm_node = Arc::clone(&node);
                        let confirm_tid = tid_str.clone();
                        let confirm_peer = peer_name.clone();
                        let res = receiver
                            .receive_from_offer_async(
                                &conn_clone,
                                ctrl_send,
                                ctrl_recv,
                                peer_id,
                                transfer_id,
                                files,
                                |_| async move {
                                    if auto_accept {
                                        return true;
                                    }
                                    let (tx, rx) = oneshot::channel();
                                    if let Ok(mut st) = confirm_node.state.write() {
                                        st.pending_offers.insert(confirm_tid.clone(), tx);
                                    }
                                    confirm_node.emit_incoming_offer(FfiIncomingOffer {
                                        transfer_id: confirm_tid.clone(),
                                        peer_id: peer_id.to_hex(),
                                        peer_name: confirm_peer,
                                        files: offer_files,
                                        total_bytes,
                                    });
                                    let accepted = tokio::select! {
                                        r = rx => r.unwrap_or(false),
                                        _ = tokio::time::sleep(OFFER_DECISION_TIMEOUT) => false,
                                    };
                                    if let Ok(mut st) = confirm_node.state.write() {
                                        st.pending_offers.remove(&confirm_tid);
                                    }
                                    accepted
                                },
                                Some(prog_tx),
                                cancel_channel().1,
                            )
                            .await;
                        let _ = prog_task.await;

                        let (status, err) = match res {
                            Ok(_) => ("completed", None),
                            Err(e) => ("failed", Some(e.to_string())),
                        };
                        node.emit_progress(FfiTransferProgress {
                            transfer_id: tid_str,
                            direction: "receive".into(),
                            peer_id: peer_id.to_hex(),
                            peer_name,
                            status: status.into(),
                            bytes_transferred: if status == "completed" {
                                total_bytes
                            } else {
                                0
                            },
                            total_bytes,
                            error: err,
                        });
                    });
                }
                ControlMessage::ClipboardUpdate { mime, payload, .. } => {
                    let allowed = !self.is_global_clipboard_paused()
                        && self
                            .device_store
                            .get(&peer_id)
                            .ok()
                            .flatten()
                            .is_some_and(|d| d.clipboard_sync);
                    if allowed
                        && let ClipboardPayload::Inline(data) = payload
                        && let Ok(guard) = self.listener.lock()
                        && let Some(ref listener) = *guard
                    {
                        if mime.starts_with("text/") {
                            if let Ok(text) = String::from_utf8(data) {
                                listener.on_clipboard_received(FfiClipboardItem {
                                    mime,
                                    text: Some(text),
                                    png_base64: None,
                                });
                            }
                        } else if mime == "image/png" {
                            listener.on_clipboard_received(FfiClipboardItem {
                                mime,
                                text: None,
                                png_base64: Some(STANDARD.encode(data)),
                            });
                        }
                    }
                }
                ControlMessage::Ping => {
                    let _ = write_control_message(
                        &mut ctrl_send,
                        &ControlMessage::Pong,
                        self.limits.max_control_message_bytes,
                    )
                    .await;
                    let _ = ctrl_send.finish();
                }
                _ => {}
            }
        }
    }

    fn emit_devices_changed(&self) {
        if let Ok(guard) = self.listener.lock()
            && let Some(ref l) = *guard
        {
            l.on_devices_changed();
        }
    }

    fn emit_incoming_offer(&self, offer: FfiIncomingOffer) {
        if let Ok(guard) = self.listener.lock()
            && let Some(ref l) = *guard
        {
            l.on_incoming_offer(offer);
        }
    }

    fn emit_progress(&self, progress: FfiTransferProgress) {
        if let Ok(guard) = self.listener.lock()
            && let Some(ref l) = *guard
        {
            l.on_transfer_progress(progress);
        }
    }
}

fn parse_device_id(hex: &str) -> Result<DeviceId, FfiError> {
    hex.trim().parse().map_err(|_| FfiError::InvalidArgument {
        reason: "invalid device_id hex".into(),
    })
}

fn detect_lan_ipv4_addrs(port: u16) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.0.2.1:80").is_ok()
        && let Ok(local) = sock.local_addr()
        && let IpAddr::V4(ip) = local.ip()
        && !ip.is_unspecified()
        && !ip.is_loopback()
    {
        out.push(format!("{ip}:{port}"));
    }
    if out.is_empty() {
        out.push(format!("127.0.0.1:{port}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAndroidSource {
        data: Vec<u8>,
        pos: Mutex<usize>,
    }

    impl AndroidContentSource for MockAndroidSource {
        fn read_chunk(&self, max_bytes: u32) -> Result<Vec<u8>, FfiError> {
            let mut pos = self.pos.lock().expect("lock");
            if *pos >= self.data.len() {
                return Ok(Vec::new());
            }
            let end = (*pos + max_bytes as usize).min(self.data.len());
            let out = self.data[*pos..end].to_vec();
            *pos = end;
            Ok(out)
        }

        fn reset(&self) -> Result<(), FfiError> {
            *self.pos.lock().expect("lock") = 0;
            Ok(())
        }
    }

    #[test]
    fn core_version_matches_core_crate() {
        assert_eq!(core_version(), quicshare_core::version());
    }

    #[test]
    fn node_defaults_to_idle_and_pairs_and_sends_stream() {
        let dir_a = tempfile::tempdir().expect("dir a");
        let dir_b = tempfile::tempdir().expect("dir b");

        let node_a = QuicShareNode::new(
            dir_a.path().join("data").to_string_lossy().into_owned(),
            dir_a.path().join("dl").to_string_lossy().into_owned(),
            "Phone A".into(),
            None,
        )
        .expect("node a");
        let node_b = QuicShareNode::new(
            dir_b.path().join("data").to_string_lossy().into_owned(),
            dir_b.path().join("dl").to_string_lossy().into_owned(),
            "Phone B".into(),
            None,
        )
        .expect("node b");

        // Zero background listeners by default!
        assert!(!node_a.is_listening());
        assert!(!node_b.is_listening());

        let offer = node_a.start_pairing_offer().expect("offer");
        let node_a_wait = Arc::clone(&node_a);
        let wait_thread = std::thread::spawn(move || node_a_wait.wait_for_pairing_offer());
        let paired_a = node_b
            .join_pairing_offer(format!("127.0.0.1:{}", offer.port), offer.code)
            .expect("join");
        let paired_b = wait_thread.join().expect("join thread").expect("wait ok");
        assert_eq!(paired_a.device_id, node_a.local_device_id());
        assert_eq!(paired_b.device_id, node_b.local_device_id());

        node_a
            .set_device_auto_accept(node_b.local_device_id(), true)
            .expect("auto accept");
        let port_a = node_a.start_listening().expect("start listen");
        assert!(node_a.is_listening());

        let payload = b"android content uri streamed bytes".to_vec();
        let src: Arc<dyn AndroidContentSource> = Arc::new(MockAndroidSource {
            data: payload.clone(),
            pos: Mutex::new(0),
        });
        let tid = node_b
            .send_content_streams(
                node_a.local_device_id(),
                vec![FfiSendItem {
                    name: "photo.jpg".into(),
                    size: payload.len() as u64,
                    source: src,
                }],
                Some(format!("127.0.0.1:{port_a}")),
            )
            .expect("send stream");
        assert!(!tid.is_empty());

        let received = dir_a.path().join("dl").join("photo.jpg");
        assert_eq!(std::fs::read(received).expect("read"), payload);

        node_a.stop_listening();
        assert!(!node_a.is_listening());
    }
}
