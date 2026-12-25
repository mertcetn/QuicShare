use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use quicshare_core::{
    BackoffPolicy, ClipboardEventSource, ClipboardSettingsStore, ClipboardSyncEngine, Connection,
    ConnectionEvent, ConnectionManager, ConnectionManagerHandle, ControlMessage, DesktopClipboard,
    DesktopClipboardWatcher, DeviceId, DeviceIdentity, FallbackKeyStore,
    FileClipboardSettingsStore, FileCollisionPolicy, FileKeyStore, FilePairedDeviceStore,
    MdnsDiscovery, OsKeyringStore, PairedDeviceStore, PairingCode, PairingConfig,
    PairingOfferServer, ProtocolLimits, QuicShareEndpoint, TransferCancelHandle, TransferError,
    TransferId, TransferProgressEvent, TransferReceiver, TransportConfig, cancel_channel,
    join_over_tcp, read_control_message, send_files, validate_device_name, write_control_message,
};
use tauri::{AppHandle, Emitter};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_notification::NotificationExt;
use tokio::sync::{mpsc, oneshot, watch};

use crate::settings::DesktopSettingsStore;
use crate::state::{
    AppSnapshot, DeviceView, FileEntryView, PairingOfferView, PendingOfferView, TransferView,
    detect_lan_ipv4_addrs, format_bytes, upsert_transfer,
};
use crate::tray::refresh_tray;

pub const EVENT_STATE_CHANGED: &str = "quicshare://state-changed";
const OFFER_DECISION_TIMEOUT: Duration = Duration::from_secs(120);
const PAIRING_CODE_TTL: Duration = Duration::from_secs(120);

struct PendingOfferEntry {
    view: PendingOfferView,
    tx: oneshot::Sender<bool>,
}

struct ActivePairingOffer {
    code: String,
    addresses: Vec<String>,
    port: u16,
    expires_at: Instant,
    cancel_tx: watch::Sender<bool>,
}

#[derive(Default)]
struct RuntimeState {
    connected_peers: HashSet<DeviceId>,
    discovered_peers: HashMap<DeviceId, Vec<SocketAddr>>,
    pending_offers: HashMap<String, PendingOfferEntry>,
    active_cancels: HashMap<String, TransferCancelHandle>,
    transfers: Vec<TransferView>,
    active_pairing: Option<ActivePairingOffer>,
    shutting_down: bool,
}

struct ShutdownHandles {
    mdns: Option<(MdnsDiscovery, String)>,
    conn_mgr_handle: Option<ConnectionManagerHandle>,
    _clipboard_guard: Option<quicshare_core::ClipboardWatchGuard>,
}

/// Shared background service managing QUIC transport, mDNS discovery, transfers,
/// clipboard synchronization, and pairing independent of any open webview window.
pub struct DesktopService {
    app: AppHandle,
    data_dir: PathBuf,
    listen_addr: String,
    identity: Arc<DeviceIdentity>,
    device_store: Arc<FilePairedDeviceStore>,
    clipboard_settings: Arc<FileClipboardSettingsStore>,
    settings_store: Arc<DesktopSettingsStore>,
    endpoint: Arc<QuicShareEndpoint>,
    conn_manager: Arc<ConnectionManager<FilePairedDeviceStore>>,
    clipboard_engine: Arc<
        ClipboardSyncEngine<DesktopClipboard, FilePairedDeviceStore, FileClipboardSettingsStore>,
    >,
    receiver: RwLock<Arc<TransferReceiver>>,
    limits: ProtocolLimits,
    runtime: RwLock<RuntimeState>,
    shutdown_handles: Mutex<ShutdownHandles>,
    global_cancel: TransferCancelHandle,
    global_cancel_rx: watch::Receiver<bool>,
}

impl DesktopService {
    /// Initializes identity, stores, QUIC endpoint, mDNS discovery, connection manager,
    /// and clipboard watcher on the shared Tokio runtime.
    pub async fn start(app: AppHandle, data_dir: PathBuf) -> Result<Arc<Self>, String> {
        tokio::fs::create_dir_all(&data_dir)
            .await
            .map_err(|e| format!("create data dir: {e}"))?;

        let explicit_data_dir =
            std::env::var_os("QUICSHARE_DATA_DIR").is_some_and(|v| !v.is_empty());
        let identity = Arc::new(load_identity(&data_dir, explicit_data_dir)?);
        let device_store = Arc::new(FilePairedDeviceStore::new(data_dir.join("devices.cbor")));
        let clipboard_settings = Arc::new(FileClipboardSettingsStore::new(
            data_dir.join("clipboard.cbor"),
        ));
        let settings_store = Arc::new(DesktopSettingsStore::new(&data_dir));
        let settings = settings_store.load()?;
        tokio::fs::create_dir_all(&settings.download_dir)
            .await
            .map_err(|e| format!("create download dir: {e}"))?;

        let limits = ProtocolLimits::default();
        let endpoint = Arc::new(
            QuicShareEndpoint::bind(
                &identity,
                Arc::clone(&device_store),
                TransportConfig::default(),
            )
            .await
            .map_err(|e| format!("bind QUIC endpoint: {e}"))?,
        );

        let sockets = endpoint.bound_sockets();
        let primary_socket = sockets
            .iter()
            .find(|s| s.is_ipv4())
            .or_else(|| sockets.first())
            .copied()
            .ok_or_else(|| "QUIC endpoint bound no local sockets".to_owned())?;
        let listen_addr = primary_socket.to_string();

        let (mdns_handle, discovery_rx) = match MdnsDiscovery::new() {
            Ok(daemon) => {
                let port = endpoint.local_port().unwrap_or(primary_socket.port());
                let adv = match daemon.advertise(&identity.device_id(), port, &[]) {
                    Ok(fullname) => Some(fullname),
                    Err(err) => {
                        tracing::warn!(error = %err, "mDNS advertise failed");
                        None
                    }
                };
                let rx = match daemon.browse(&identity.device_id()) {
                    Ok(r) => Some(r),
                    Err(err) => {
                        tracing::warn!(error = %err, "mDNS browse failed");
                        None
                    }
                };
                match (adv, rx) {
                    (Some(fullname), Some(rx)) => (Some((daemon, fullname)), Some(rx)),
                    (_, rx) => {
                        let _ = daemon.shutdown();
                        (None, rx)
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "mDNS unavailable; LAN auto-discovery disabled");
                (None, None)
            }
        };

        let discovery_rx = discovery_rx.unwrap_or_else(|| {
            let (_tx, rx) = mpsc::channel(1);
            rx
        });

        let conn_manager = Arc::new(ConnectionManager::new(
            Arc::clone(&endpoint),
            Arc::clone(&device_store),
            BackoffPolicy::default(),
        ));
        let conn_events_rx = conn_manager.subscribe();
        let conn_mgr_handle = conn_manager.start(discovery_rx);

        let clipboard_engine = Arc::new(ClipboardSyncEngine::new(
            identity.device_id(),
            Arc::new(DesktopClipboard::new()),
            Arc::clone(&device_store),
            Arc::clone(&clipboard_settings),
            limits,
        ));

        let receiver = Arc::new(TransferReceiver::new(
            &settings.download_dir,
            limits,
            FileCollisionPolicy::Rename,
        ));

        let (global_cancel, global_cancel_rx) = cancel_channel();

        let service = Arc::new(Self {
            app,
            data_dir,
            listen_addr,
            identity,
            device_store,
            clipboard_settings,
            settings_store,
            endpoint,
            conn_manager,
            clipboard_engine,
            receiver: RwLock::new(receiver),
            limits,
            runtime: RwLock::new(RuntimeState::default()),
            shutdown_handles: Mutex::new(ShutdownHandles {
                mdns: mdns_handle,
                conn_mgr_handle: Some(conn_mgr_handle),
                _clipboard_guard: None,
            }),
            global_cancel,
            global_cancel_rx,
        });

        // Start event-driven clipboard watcher.
        let (clip_tx, mut clip_rx) = mpsc::channel::<()>(16);
        match DesktopClipboardWatcher::new().start(clip_tx) {
            Ok(guard) => {
                if let Ok(mut handles) = service.shutdown_handles.lock() {
                    handles._clipboard_guard = Some(guard);
                }
                let svc = Arc::clone(&service);
                tokio::spawn(async move {
                    while clip_rx.recv().await.is_some() {
                        let peers = svc.connected_peer_connections();
                        if let Err(err) = svc.clipboard_engine.on_local_change(&peers).await {
                            tracing::debug!(error = %err, "clipboard sync skipped");
                        }
                    }
                });
            }
            Err(err) => {
                tracing::warn!(error = %err, "clipboard watcher unavailable; receive-only mode");
            }
        }

        // Start connection lifecycle listener.
        {
            let svc = Arc::clone(&service);
            let mut rx = conn_events_rx;
            tokio::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(ConnectionEvent::PeerDiscovered { device_id, addrs }) => {
                            if let Ok(mut rt) = svc.runtime.write() {
                                rt.discovered_peers.insert(device_id, addrs);
                            }
                            svc.notify_state_changed();
                        }
                        Ok(ConnectionEvent::Connected { device_id, .. }) => {
                            if let Ok(mut rt) = svc.runtime.write() {
                                rt.connected_peers.insert(device_id);
                            }
                            if let Some(conn) = svc.conn_manager.get_connection(&device_id) {
                                let reader_svc = Arc::clone(&svc);
                                tokio::spawn(async move {
                                    reader_svc.serve_connection_streams(device_id, conn).await;
                                });
                            }
                            svc.notify_state_changed();
                        }
                        Ok(ConnectionEvent::Disconnected { device_id }) => {
                            if let Ok(mut rt) = svc.runtime.write() {
                                rt.connected_peers.remove(&device_id);
                            }
                            svc.notify_state_changed();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            svc.notify_state_changed();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }

        Ok(service)
    }

    fn connected_peer_connections(&self) -> Vec<(DeviceId, Connection)> {
        self.conn_manager
            .connected_peers()
            .into_iter()
            .filter_map(|id| self.conn_manager.get_connection(&id).map(|c| (id, c)))
            .collect()
    }

    async fn serve_connection_streams(self: Arc<Self>, peer_id: DeviceId, conn: Connection) {
        loop {
            let (mut ctrl_send, mut ctrl_recv) = match conn.accept_bi().await {
                Ok(streams) => streams,
                Err(_) => break,
            };
            let first_msg =
                match read_control_message(&mut ctrl_recv, self.limits.max_control_message_bytes)
                    .await
                {
                    Ok(Some(msg)) => msg,
                    Ok(None) | Err(_) => break,
                };

            match first_msg {
                ControlMessage::TransferOffer { transfer_id, files } => {
                    let svc = Arc::clone(&self);
                    let conn_clone = conn.clone();
                    tokio::spawn(async move {
                        let peer_record = svc.device_store.get(&peer_id).ok().flatten();
                        let peer_name = peer_record
                            .as_ref()
                            .map(|d| d.device_name.clone())
                            .unwrap_or_else(|| peer_id.short_id());
                        let auto_accept = peer_record.as_ref().is_some_and(|d| d.auto_accept);

                        let transfer_id_str = transfer_id.to_string();
                        let file_entries: Vec<FileEntryView> = files
                            .iter()
                            .map(|f| FileEntryView {
                                name: f.name.clone(),
                                size: f.size,
                            })
                            .collect();
                        let total_bytes: u64 = files.iter().map(|f| f.size).sum();

                        let (cancel_handle, cancel_rx) = cancel_channel();
                        if let Ok(mut rt) = svc.runtime.write() {
                            rt.active_cancels
                                .insert(transfer_id_str.clone(), cancel_handle);
                            upsert_transfer(
                                &mut rt.transfers,
                                TransferView {
                                    transfer_id: transfer_id_str.clone(),
                                    direction: "receive".into(),
                                    peer_id: peer_id.to_hex(),
                                    peer_name: peer_name.clone(),
                                    files: file_entries.clone(),
                                    total_bytes,
                                    bytes_transferred: 0,
                                    status: if auto_accept {
                                        "active".into()
                                    } else {
                                        "pending".into()
                                    },
                                    error: None,
                                    saved_paths: Vec::new(),
                                },
                            );
                        }
                        svc.notify_state_changed();

                        let receiver =
                            svc.receiver
                                .read()
                                .map(|g| Arc::clone(&g))
                                .unwrap_or_else(|_| {
                                    Arc::new(TransferReceiver::new(
                                        svc.data_dir.join("received"),
                                        svc.limits,
                                        FileCollisionPolicy::Rename,
                                    ))
                                });

                        let (prog_tx, mut prog_rx) = mpsc::channel::<TransferProgressEvent>(32);
                        let prog_svc = Arc::clone(&svc);
                        let prog_tid = transfer_id_str.clone();
                        let prog_task = tokio::spawn(async move {
                            while let Some(ev) = prog_rx.recv().await {
                                if let Ok(mut rt) = prog_svc.runtime.write()
                                    && let Some(entry) =
                                        rt.transfers.iter_mut().find(|t| t.transfer_id == prog_tid)
                                {
                                    entry.status = "active".into();
                                    entry.bytes_transferred = ev.total_bytes_transferred;
                                    if ev.total_bytes > 0 {
                                        entry.total_bytes = ev.total_bytes;
                                    }
                                }
                                prog_svc.notify_state_changed();
                            }
                        });

                        let confirm_svc = Arc::clone(&svc);
                        let confirm_tid = transfer_id_str.clone();
                        let confirm_peer_name = peer_name.clone();
                        let confirm_files = file_entries;
                        let mut shutdown_rx = svc.global_cancel_rx.clone();

                        let result = receiver
                            .receive_from_offer_async(
                                &conn_clone,
                                ctrl_send,
                                ctrl_recv,
                                peer_id,
                                transfer_id,
                                files,
                                |_info| async move {
                                    if auto_accept {
                                        return true;
                                    }
                                    let (tx, rx) = oneshot::channel::<bool>();
                                    let view = PendingOfferView {
                                        transfer_id: confirm_tid.clone(),
                                        peer_id: peer_id.to_hex(),
                                        peer_short_id: peer_id.short_id(),
                                        peer_name: confirm_peer_name.clone(),
                                        files: confirm_files.clone(),
                                        total_bytes,
                                    };
                                    if let Ok(mut rt) = confirm_svc.runtime.write() {
                                        rt.pending_offers
                                            .insert(confirm_tid.clone(), PendingOfferEntry { view, tx });
                                    }
                                    confirm_svc.notify_state_changed();
                                    confirm_svc.show_notification(
                                        &format!("Incoming from {confirm_peer_name}"),
                                        &format!(
                                            "{} file(s), {} — open QuicShare or the tray menu to accept or reject.",
                                            confirm_files.len(),
                                            format_bytes(total_bytes)
                                        ),
                                    );

                                    let decision = tokio::select! {
                                        res = rx => res.unwrap_or(false),
                                        _ = tokio::time::sleep(OFFER_DECISION_TIMEOUT) => false,
                                        _ = shutdown_rx.changed() => false,
                                    };

                                    if let Ok(mut rt) = confirm_svc.runtime.write() {
                                        rt.pending_offers.remove(&confirm_tid);
                                        if let Some(entry) = rt
                                            .transfers
                                            .iter_mut()
                                            .find(|t| t.transfer_id == confirm_tid)
                                            && decision
                                        {
                                            entry.status = "active".into();
                                        }
                                    }
                                    confirm_svc.notify_state_changed();
                                    decision
                                },
                                Some(prog_tx),
                                cancel_rx,
                            )
                            .await;

                        let _ = prog_task.await;

                        match result {
                            Ok(summary) => {
                                let saved: Vec<String> = summary
                                    .files
                                    .iter()
                                    .map(|f| f.path.display().to_string())
                                    .collect();
                                if let Ok(mut rt) = svc.runtime.write()
                                    && let Some(entry) = rt
                                        .transfers
                                        .iter_mut()
                                        .find(|t| t.transfer_id == transfer_id_str)
                                {
                                    entry.bytes_transferred = entry.total_bytes;
                                }
                                svc.finish_transfer(&transfer_id_str, "completed", None, saved);
                                svc.show_notification(
                                    "Transfer Received",
                                    &format!(
                                        "Saved {} file(s) from {peer_name}.",
                                        summary.files.len()
                                    ),
                                );
                            }
                            Err(TransferError::Rejected { reason }) => {
                                svc.finish_transfer(
                                    &transfer_id_str,
                                    "rejected",
                                    reason,
                                    Vec::new(),
                                );
                            }
                            Err(TransferError::Cancelled) => {
                                svc.finish_transfer(
                                    &transfer_id_str,
                                    "cancelled",
                                    None,
                                    Vec::new(),
                                );
                            }
                            Err(err) => {
                                tracing::warn!(
                                    peer = %peer_id.short_id(),
                                    error = %err,
                                    "incoming transfer failed"
                                );
                                svc.finish_transfer(
                                    &transfer_id_str,
                                    "failed",
                                    Some(err.to_string()),
                                    Vec::new(),
                                );
                            }
                        }
                    });
                }
                ControlMessage::ClipboardUpdate {
                    seq,
                    origin_device_id,
                    mime,
                    payload,
                } => {
                    match self.clipboard_engine.handle_incoming_update(
                        peer_id,
                        seq,
                        origin_device_id,
                        &mime,
                        payload,
                    ) {
                        Ok(true) => tracing::debug!(
                            peer = %peer_id.short_id(),
                            seq,
                            "applied remote clipboard update"
                        ),
                        Ok(false) => {}
                        Err(err) => tracing::warn!(
                            peer = %peer_id.short_id(),
                            error = %err,
                            "rejected remote clipboard update"
                        ),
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
                _ => {
                    tracing::debug!(peer = %peer_id.short_id(), "ignoring unexpected control message");
                }
            }
        }
    }

    /// Emits `quicshare://state-changed` to open webviews and refreshes the system tray menu.
    pub fn notify_state_changed(&self) {
        let snapshot = self.snapshot();
        refresh_tray(&self.app, &snapshot);
        let _ = self.app.emit(EVENT_STATE_CHANGED, &snapshot);
    }

    /// Returns a full serializable snapshot of the current desktop state.
    pub fn snapshot(&self) -> AppSnapshot {
        let settings = self.settings_store.load().unwrap_or_else(|_| {
            crate::settings::DesktopSettings::default_for_data_dir(&self.data_dir)
        });
        let global_paused = self
            .clipboard_settings
            .load()
            .map(|s| s.global_paused)
            .unwrap_or(false);
        let autostart_enabled = self.app.autolaunch().is_enabled().unwrap_or(false);
        let paired = self.device_store.list().unwrap_or_default();

        let (devices, pending_offers, transfers, active_pairing) = {
            let rt = self.runtime.read().ok();
            let devices = paired
                .into_iter()
                .map(|d| DeviceView {
                    device_id: d.device_id.to_hex(),
                    short_id: d.device_id.short_id(),
                    device_name: d.device_name,
                    paired_at_unix: d.paired_at_unix,
                    auto_accept: d.auto_accept,
                    clipboard_sync: d.clipboard_sync,
                    connected: rt
                        .as_ref()
                        .is_some_and(|r| r.connected_peers.contains(&d.device_id)),
                    discovered: rt
                        .as_ref()
                        .is_some_and(|r| r.discovered_peers.contains_key(&d.device_id)),
                })
                .collect();

            let pending_offers = rt
                .as_ref()
                .map(|r| r.pending_offers.values().map(|e| e.view.clone()).collect())
                .unwrap_or_default();

            let transfers = rt.as_ref().map(|r| r.transfers.clone()).unwrap_or_default();

            let active_pairing = rt.as_ref().and_then(|r| {
                r.active_pairing.as_ref().map(|p| {
                    let now = Instant::now();
                    let rem = p.expires_at.saturating_duration_since(now).as_secs();
                    PairingOfferView {
                        active: rem > 0,
                        code: p.code.clone(),
                        addresses: p.addresses.clone(),
                        port: p.port,
                        expires_in_secs: rem,
                    }
                })
            });

            (devices, pending_offers, transfers, active_pairing)
        };

        AppSnapshot {
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            core_version: quicshare_core::version().to_owned(),
            local_device_id: self.identity.device_id().to_hex(),
            local_short_id: self.identity.device_id().short_id(),
            device_name: settings.device_name,
            listen_addr: self.listen_addr.clone(),
            data_dir: self.data_dir.display().to_string(),
            download_dir: settings.download_dir.display().to_string(),
            global_clipboard_paused: global_paused,
            autostart_enabled,
            last_drop_target: settings.last_drop_target,
            devices,
            pending_offers,
            transfers,
            active_pairing,
        }
    }

    /// Starts a temporary SPAKE2 TCP pairing offer server and returns its display code and LAN address.
    pub async fn start_pairing_offer(self: &Arc<Self>) -> Result<PairingOfferView, String> {
        self.cancel_pairing_offer();
        let settings = self.settings_store.load()?;
        let bind_addr: SocketAddr = "0.0.0.0:0".parse().expect("valid bind addr");
        let config = PairingConfig {
            code_ttl: PAIRING_CODE_TTL,
            ..PairingConfig::default()
        };

        let server = PairingOfferServer::bind(bind_addr, &settings.device_name, config)
            .await
            .map_err(|e| e.to_string())?;
        let local_addr = server.local_addr().map_err(|e| e.to_string())?;
        let code = server.display_code().map_err(|e| e.to_string())?;
        let port = local_addr.port();
        let addresses = detect_lan_ipv4_addrs(port);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let expires_at = Instant::now() + PAIRING_CODE_TTL;

        let view = PairingOfferView {
            active: true,
            code: code.clone(),
            addresses: addresses.clone(),
            port,
            expires_in_secs: PAIRING_CODE_TTL.as_secs(),
        };

        if let Ok(mut rt) = self.runtime.write() {
            rt.active_pairing = Some(ActivePairingOffer {
                code,
                addresses,
                port,
                expires_at,
                cancel_tx,
            });
        }
        self.notify_state_changed();

        let svc = Arc::clone(self);
        tokio::spawn(async move {
            let identity = Arc::clone(&svc.identity);
            let store = Arc::clone(&svc.device_store);
            let outcome = tokio::select! {
                _ = cancel_rx.changed() => None,
                res = server.accept_until_paired(&identity, &*store) => Some(res),
            };

            if let Ok(mut rt) = svc.runtime.write() {
                rt.active_pairing = None;
            }
            if let Some(Ok(peer)) = outcome {
                svc.show_notification(
                    "Device Paired",
                    &format!(
                        "Paired with {} ({}).",
                        peer.device_name,
                        peer.device_id.short_id()
                    ),
                );
            }
            svc.notify_state_changed();
        });

        Ok(view)
    }

    pub fn cancel_pairing_offer(&self) {
        if let Ok(mut rt) = self.runtime.write()
            && let Some(active) = rt.active_pairing.take()
        {
            let _ = active.cancel_tx.send(true);
        }
        self.notify_state_changed();
    }

    /// Joins an active pairing offer hosted at `addr` using `code`.
    pub async fn join_pairing_offer(&self, addr: &str, code: &str) -> Result<DeviceView, String> {
        let parsed_addr: SocketAddr = addr
            .trim()
            .parse()
            .map_err(|_| "Enter a valid address like 192.168.1.10:45000".to_owned())?;
        let parsed_code = PairingCode::parse(code).map_err(|e| e.to_string())?;
        let settings = self.settings_store.load()?;
        let peer = join_over_tcp(
            parsed_addr,
            parsed_code,
            &settings.device_name,
            PairingConfig::default(),
            &self.identity,
            &*self.device_store,
        )
        .await
        .map_err(|e| e.to_string())?;

        self.show_notification(
            "Device Paired",
            &format!(
                "Paired with {} ({}).",
                peer.device_name,
                peer.device_id.short_id()
            ),
        );
        self.notify_state_changed();

        Ok(DeviceView {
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

    /// Validates paths and starts a background streaming file transfer to the chosen paired peer.
    pub async fn send_files_to_peer(
        self: &Arc<Self>,
        device_id_hex: &str,
        paths: Vec<PathBuf>,
    ) -> Result<String, String> {
        if paths.is_empty() {
            return Err("Select at least one file to send.".into());
        }
        let target_id: DeviceId = device_id_hex
            .trim()
            .parse()
            .map_err(|_| "Invalid device ID.".to_owned())?;
        let target_device = self
            .device_store
            .get(&target_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Selected device is not paired.".to_owned())?;

        let mut file_entries = Vec::with_capacity(paths.len());
        let mut total_bytes = 0u64;
        for path in &paths {
            let meta = tokio::fs::metadata(path)
                .await
                .map_err(|e| format!("Cannot read `{}`: {e}", path.display()))?;
            if !meta.is_file() {
                return Err(format!(
                    "`{}` is not a regular file (folders are not yet supported).",
                    path.display()
                ));
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into());
            total_bytes = total_bytes.saturating_add(meta.len());
            file_entries.push(FileEntryView {
                name,
                size: meta.len(),
            });
        }

        let job_id = TransferId::generate()
            .map_err(|e| e.to_string())?
            .to_string();
        let (cancel_handle, cancel_rx) = cancel_channel();

        if let Ok(mut rt) = self.runtime.write() {
            rt.active_cancels.insert(job_id.clone(), cancel_handle);
            upsert_transfer(
                &mut rt.transfers,
                TransferView {
                    transfer_id: job_id.clone(),
                    direction: "send".into(),
                    peer_id: target_id.to_hex(),
                    peer_name: target_device.device_name.clone(),
                    files: file_entries.clone(),
                    total_bytes,
                    bytes_transferred: 0,
                    status: "active".into(),
                    error: None,
                    saved_paths: Vec::new(),
                },
            );
        }
        self.notify_state_changed();

        let svc = Arc::clone(self);
        let task_job_id = job_id.clone();
        let peer_name = target_device.device_name;
        tokio::spawn(async move {
            let conn = match svc.conn_manager.get_connection(&target_id) {
                Some(c) => Ok(c),
                None => {
                    let addrs = svc
                        .runtime
                        .read()
                        .ok()
                        .and_then(|rt| rt.discovered_peers.get(&target_id).cloned())
                        .unwrap_or_default();
                    if addrs.is_empty() {
                        Err("Peer is offline or not yet discovered on LAN.".to_owned())
                    } else {
                        svc.endpoint
                            .connect(&target_id, &addrs)
                            .await
                            .map_err(|e| e.to_string())
                    }
                }
            };

            let conn = match conn {
                Ok(c) => c,
                Err(msg) => {
                    svc.finish_transfer(&task_job_id, "failed", Some(msg), Vec::new());
                    return;
                }
            };

            let (prog_tx, mut prog_rx) = mpsc::channel::<TransferProgressEvent>(32);
            let prog_svc = Arc::clone(&svc);
            let prog_job_id = task_job_id.clone();
            let prog_task = tokio::spawn(async move {
                while let Some(ev) = prog_rx.recv().await {
                    if let Ok(mut rt) = prog_svc.runtime.write()
                        && let Some(entry) = rt
                            .transfers
                            .iter_mut()
                            .find(|t| t.transfer_id == prog_job_id)
                    {
                        entry.bytes_transferred = ev.total_bytes_transferred;
                        if ev.total_bytes > 0 {
                            entry.total_bytes = ev.total_bytes;
                        }
                    }
                    prog_svc.notify_state_changed();
                }
            });

            let result = send_files(&conn, &paths, svc.limits, Some(prog_tx), cancel_rx).await;
            let _ = prog_task.await;

            match result {
                Ok(summary) => {
                    if let Ok(mut rt) = svc.runtime.write()
                        && let Some(entry) = rt
                            .transfers
                            .iter_mut()
                            .find(|t| t.transfer_id == task_job_id)
                    {
                        entry.bytes_transferred = entry.total_bytes;
                    }
                    svc.finish_transfer(&task_job_id, "completed", None, Vec::new());
                    svc.show_notification(
                        "Transfer Sent",
                        &format!(
                            "Sent {} file(s) ({}) to {}.",
                            summary.files_sent,
                            format_bytes(summary.total_bytes_sent),
                            peer_name
                        ),
                    );
                }
                Err(TransferError::Rejected { reason }) => {
                    svc.finish_transfer(
                        &task_job_id,
                        "rejected",
                        reason.or_else(|| Some("Rejected by receiver".into())),
                        Vec::new(),
                    );
                }
                Err(TransferError::Cancelled) => {
                    svc.finish_transfer(&task_job_id, "cancelled", None, Vec::new());
                }
                Err(err) => {
                    svc.finish_transfer(&task_job_id, "failed", Some(err.to_string()), Vec::new());
                }
            }
        });

        Ok(job_id)
    }

    /// Resolves a pending incoming transfer offer by accepting or rejecting it.
    pub fn respond_to_offer(&self, transfer_id: &str, accept: bool) -> Result<(), String> {
        let entry = self
            .runtime
            .write()
            .map_err(|_| "runtime lock poisoned".to_owned())?
            .pending_offers
            .remove(transfer_id);
        match entry {
            Some(offer) => {
                let _ = offer.tx.send(accept);
                self.notify_state_changed();
                Ok(())
            }
            None => Err("Offer is no longer pending.".into()),
        }
    }

    /// Requests cancellation of an active transfer.
    pub fn cancel_transfer(&self, transfer_id: &str) -> Result<(), String> {
        let handle = self
            .runtime
            .read()
            .map_err(|_| "runtime lock poisoned".to_owned())?
            .active_cancels
            .get(transfer_id)
            .cloned();
        if let Some(h) = handle {
            h.cancel();
            Ok(())
        } else {
            Err("Transfer is no longer active.".into())
        }
    }

    pub fn set_device_clipboard_sync(
        &self,
        device_id_hex: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let id: DeviceId = device_id_hex
            .trim()
            .parse()
            .map_err(|_| "Invalid device ID.".to_owned())?;
        let found = self
            .device_store
            .set_clipboard_sync(&id, enabled)
            .map_err(|e| e.to_string())?;
        if !found {
            return Err("Paired device not found.".into());
        }
        self.notify_state_changed();
        Ok(())
    }

    pub fn set_device_auto_accept(&self, device_id_hex: &str, enabled: bool) -> Result<(), String> {
        let id: DeviceId = device_id_hex
            .trim()
            .parse()
            .map_err(|_| "Invalid device ID.".to_owned())?;
        let found = self
            .device_store
            .set_auto_accept(&id, enabled)
            .map_err(|e| e.to_string())?;
        if !found {
            return Err("Paired device not found.".into());
        }
        self.notify_state_changed();
        Ok(())
    }

    pub fn remove_device(&self, device_id_hex: &str) -> Result<(), String> {
        let id: DeviceId = device_id_hex
            .trim()
            .parse()
            .map_err(|_| "Invalid device ID.".to_owned())?;
        self.device_store.remove(&id).map_err(|e| e.to_string())?;
        if let Some(conn) = self.conn_manager.get_connection(&id) {
            conn.close(0u32.into(), b"unpaired");
        }
        if let Ok(mut rt) = self.runtime.write() {
            rt.connected_peers.remove(&id);
            rt.discovered_peers.remove(&id);
        }
        self.notify_state_changed();
        Ok(())
    }

    pub fn set_global_clipboard_paused(&self, paused: bool) -> Result<(), String> {
        self.clipboard_engine
            .set_global_paused(paused)
            .map_err(|e| e.to_string())?;
        self.notify_state_changed();
        Ok(())
    }

    pub fn update_device_name(&self, name: &str) -> Result<(), String> {
        let valid = validate_device_name(name).map_err(|e| e.to_string())?;
        let mut settings = self.settings_store.load()?;
        settings.device_name = valid;
        self.settings_store.save(&settings)?;
        self.notify_state_changed();
        Ok(())
    }

    pub async fn update_download_dir(&self, dir: PathBuf) -> Result<(), String> {
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("Cannot create directory `{}`: {e}", dir.display()))?;
        let mut settings = self.settings_store.load()?;
        settings.download_dir = dir.clone();
        self.settings_store.save(&settings)?;
        let new_receiver = Arc::new(TransferReceiver::new(
            &dir,
            self.limits,
            FileCollisionPolicy::Rename,
        ));
        if let Ok(mut guard) = self.receiver.write() {
            *guard = new_receiver;
        }
        self.notify_state_changed();
        Ok(())
    }

    pub fn set_last_drop_target(&self, device_id_hex: Option<String>) -> Result<(), String> {
        let mut settings = self.settings_store.load()?;
        settings.last_drop_target = device_id_hex.filter(|s| !s.trim().is_empty());
        self.settings_store.save(&settings)?;
        self.notify_state_changed();
        Ok(())
    }

    /// Gracefully shuts down background services, cancels active transfers, and stops mDNS.
    pub async fn shutdown(&self) {
        let already = {
            if let Ok(mut rt) = self.runtime.write() {
                if rt.shutting_down {
                    true
                } else {
                    rt.shutting_down = true;
                    if let Some(active) = rt.active_pairing.take() {
                        let _ = active.cancel_tx.send(true);
                    }
                    for (_, offer) in rt.pending_offers.drain() {
                        let _ = offer.tx.send(false);
                    }
                    for (_, handle) in rt.active_cancels.drain() {
                        handle.cancel();
                    }
                    false
                }
            } else {
                true
            }
        };
        if already {
            return;
        }

        self.global_cancel.cancel();

        let (mdns, conn_mgr_handle) = {
            if let Ok(mut handles) = self.shutdown_handles.lock() {
                handles._clipboard_guard.take();
                (handles.mdns.take(), handles.conn_mgr_handle.take())
            } else {
                (None, None)
            }
        };

        if let Some(handle) = conn_mgr_handle {
            handle.shutdown().await;
        }
        if let Some((daemon, fullname)) = mdns {
            let _ = daemon.unregister(&fullname);
            let _ = daemon.shutdown();
        }
        self.endpoint.close().await;
    }

    fn finish_transfer(
        &self,
        transfer_id: &str,
        status: &str,
        error: Option<String>,
        saved_paths: Vec<String>,
    ) {
        if let Ok(mut rt) = self.runtime.write() {
            rt.active_cancels.remove(transfer_id);
            if let Some(entry) = rt
                .transfers
                .iter_mut()
                .find(|t| t.transfer_id == transfer_id)
            {
                entry.status = status.to_owned();
                entry.error = error;
                entry.saved_paths = saved_paths;
            }
        }
        self.notify_state_changed();
    }

    fn show_notification(&self, title: &str, body: &str) {
        if let Err(err) = self
            .app
            .notification()
            .builder()
            .title(title)
            .body(body)
            .show()
        {
            tracing::debug!(error = %err, "desktop notification failed");
        }
    }
}

fn load_identity(data_dir: &Path, explicit_data_dir: bool) -> Result<DeviceIdentity, String> {
    let file_store = FileKeyStore::new(data_dir.join("identity.key"));
    if explicit_data_dir {
        return DeviceIdentity::load_or_generate(&file_store).map_err(|e| e.to_string());
    }
    let store = FallbackKeyStore::new(OsKeyringStore::default(), file_store);
    DeviceIdentity::load_or_generate(&store).map_err(|e| e.to_string())
}
