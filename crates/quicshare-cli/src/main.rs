use std::collections::HashMap;
use std::io::{self, BufRead, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use quicshare_core::{
    ClipboardEventSource, ClipboardSettingsStore, ClipboardSyncEngine, Connection, ControlMessage,
    DeviceId, DeviceIdentity, DiscoveryEvent, FallbackKeyStore, FileClipboardSettingsStore,
    FileCollisionPolicy, FileKeyStore, FilePairedDeviceStore, MdnsDiscovery, PairedDevice,
    PairedDeviceStore, PairingCode, PairingConfig, PairingOfferServer, ProtocolLimits,
    QuicShareEndpoint, TransferOfferInfo, TransferReceiver, TransportConfig, cancel_channel,
    device_id_from_endpoint_id, device_id_hash, join_over_tcp, read_control_message, send_files,
    validate_device_name, write_control_message,
};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
use quicshare_core::{DesktopClipboard, DesktopClipboardWatcher, OsKeyringStore};

const DEFAULT_PAIR_BIND: &str = "0.0.0.0:0";
const DEFAULT_DAEMON_BIND: &str = "0.0.0.0:0";

/// Command-line interface for QuicShare.
#[derive(Debug, Parser)]
#[command(
    name = "quicshare-cli",
    version,
    about = "Fast, end-to-end encrypted LAN file sharing"
)]
struct Cli {
    /// Directory storing device state (`devices.cbor`, `clipboard.cbor`, and fallback `identity.key`).
    #[arg(long, global = true, env = "QUICSHARE_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Key storage backend (`auto` uses OS keyring unless `--data-dir` is explicitly set).
    #[arg(long, global = true, value_enum, default_value_t = KeyStoreMode::Auto)]
    key_store: KeyStoreMode,

    /// Display name advertised to peers during pairing.
    #[arg(long, global = true, env = "QUICSHARE_DEVICE_NAME")]
    name: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum KeyStoreMode {
    Auto,
    File,
    Keyring,
}

#[derive(Debug, Subcommand)]
enum ClipboardCommand {
    /// Enable clipboard sync for a paired device.
    Enable { device: String },

    /// Disable clipboard sync for a paired device.
    Disable { device: String },

    /// Globally pause clipboard sync across all devices.
    Pause,

    /// Resume global clipboard sync.
    Resume,

    /// Show global pause state and per-device clipboard sync toggles.
    Status,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Pair with another device using a short single-use SPAKE2 code.
    Pair {
        /// Join an existing pairing offer at `<ip>:<port>`. If omitted, hosts a new offer.
        #[arg(long)]
        join: Option<SocketAddr>,

        /// Pairing code (`XXX-XXX`) when using `--join`. Prompts interactively if omitted.
        #[arg(long)]
        code: Option<String>,

        /// Local bind address when hosting a pairing offer.
        #[arg(long, default_value = DEFAULT_PAIR_BIND)]
        bind: SocketAddr,

        /// Pairing code lifetime in seconds when hosting an offer.
        #[arg(long, default_value_t = 120)]
        ttl: u64,
    },

    /// List all paired devices and their pinned public-key IDs.
    Devices,

    /// Send one or more files to a paired device.
    Send {
        /// Paired device name, ID prefix, or full 64-char hex device ID.
        device: String,

        /// One or more files to send.
        #[arg(required = true)]
        paths: Vec<PathBuf>,

        /// Direct peer socket address `<ip>:<port>` (skips mDNS discovery).
        #[arg(long)]
        addr: Option<SocketAddr>,

        /// Optional custom mDNS port for isolated LAN testing.
        #[arg(long)]
        mdns_port: Option<u16>,

        /// Maximum seconds to wait for mDNS discovery when `--addr` is omitted.
        #[arg(long, default_value_t = 10)]
        discover_timeout: u64,
    },

    /// Listen for incoming encrypted file transfers (and optional clipboard sync).
    Daemon {
        /// Directory where received files are saved (defaults to `<data-dir>/received`).
        #[arg(long)]
        out_dir: Option<PathBuf>,

        /// Local UDP bind address for QUIC.
        #[arg(long, default_value = DEFAULT_DAEMON_BIND)]
        bind: SocketAddr,

        /// Automatically accept incoming offers from paired devices without prompting.
        #[arg(long, default_value_t = false)]
        auto_accept: bool,

        /// Enable desktop clipboard sync for clipboard-enabled paired devices.
        #[arg(long, default_value_t = false)]
        clipboard_sync: bool,

        /// Disable mDNS LAN advertisement.
        #[arg(long, default_value_t = false)]
        no_mdns: bool,

        /// Optional custom mDNS port for isolated LAN testing.
        #[arg(long)]
        mdns_port: Option<u16>,
    },

    /// Configure global pause and per-device clipboard sync toggles.
    Clipboard {
        #[command(subcommand)]
        action: ClipboardCommand,
    },

    /// Remove a paired device and unpin its public key.
    Remove {
        /// Paired device name, ID prefix, or full 64-char hex device ID.
        device: String,
    },
}

fn banner() -> String {
    format!(
        "quicshare-cli {} (core {})",
        env!("CARGO_PKG_VERSION"),
        quicshare_core::version()
    )
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init();
}

fn default_data_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        if let Some(app_data) = std::env::var_os("APPDATA") {
            return Ok(PathBuf::from(app_data).join("QuicShare"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("QuicShare"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(xdg).join("quicshare"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            return Ok(PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("quicshare"));
        }
    }
    Err("could not determine default data directory; pass --data-dir".into())
}

fn resolve_device_name(explicit: Option<String>) -> Result<String, String> {
    let raw = explicit
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "quicshare-device".into());
    validate_device_name(&raw).map_err(|err| err.to_string())
}

fn load_identity(
    data_dir: &Path,
    explicit_data_dir: bool,
    mode: KeyStoreMode,
) -> Result<DeviceIdentity, String> {
    let file_store = FileKeyStore::new(data_dir.join("identity.key"));
    let use_file_only = match mode {
        KeyStoreMode::File => true,
        KeyStoreMode::Keyring => false,
        KeyStoreMode::Auto => explicit_data_dir,
    };

    if use_file_only {
        return DeviceIdentity::load_or_generate(&file_store).map_err(|err| err.to_string());
    }

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    {
        let keyring = OsKeyringStore::default();
        if mode == KeyStoreMode::Keyring {
            DeviceIdentity::load_or_generate(&keyring).map_err(|err| err.to_string())
        } else {
            let store = FallbackKeyStore::new(keyring, file_store);
            DeviceIdentity::load_or_generate(&store).map_err(|err| err.to_string())
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = mode;
        DeviceIdentity::load_or_generate(&file_store).map_err(|err| err.to_string())
    }
}

fn transport_config_for_bind(bind: SocketAddr) -> TransportConfig {
    match bind {
        SocketAddr::V4(v4) => TransportConfig {
            bind_addr_v4: Some(v4),
            bind_addr_v6: None,
            relay_url: None,
        },
        SocketAddr::V6(v6) => TransportConfig {
            bind_addr_v4: None,
            bind_addr_v6: Some(v6),
            relay_url: None,
        },
    }
}

fn resolve_device_query(
    store: &impl PairedDeviceStore,
    query: &str,
) -> Result<PairedDevice, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("device query must not be empty".into());
    }
    let devices = store.list().map_err(|err| err.to_string())?;
    if devices.is_empty() {
        return Err("no paired devices found; run `quicshare-cli pair` first".into());
    }

    if let Ok(exact_id) = trimmed.parse::<DeviceId>()
        && let Some(found) = devices.iter().find(|d| d.device_id == exact_id)
    {
        return Ok(found.clone());
    }

    let lower = trimmed.to_ascii_lowercase();
    let name_matches: Vec<&PairedDevice> = devices
        .iter()
        .filter(|d| d.device_name.to_ascii_lowercase() == lower)
        .collect();
    if name_matches.len() == 1 {
        return Ok(name_matches[0].clone());
    }
    if name_matches.len() > 1 {
        return Err(format!(
            "ambiguous device name `{trimmed}` ({} matches); use a device ID prefix",
            name_matches.len()
        ));
    }

    let prefix_matches: Vec<&PairedDevice> = devices
        .iter()
        .filter(|d| d.device_id.to_hex().starts_with(&lower))
        .collect();
    match prefix_matches.as_slice() {
        [single] => Ok((*single).clone()),
        [] => Err(format!("no paired device matching `{trimmed}`")),
        many => Err(format!(
            "ambiguous device ID prefix `{trimmed}` ({} matches); provide more characters",
            many.len()
        )),
    }
}

fn prompt_line(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|err| err.to_string())?;
    let mut line = String::new();
    let stdin = io::stdin();
    let read = stdin
        .lock()
        .read_line(&mut line)
        .map_err(|err| err.to_string())?;
    if read == 0 {
        return Err("unexpected EOF while reading input".into());
    }
    Ok(line)
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn short_hash_hex(hash: &[u8; 32]) -> String {
    let mut out = String::with_capacity(16);
    for byte in &hash[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn confirm_incoming_offer(info: &TransferOfferInfo, peer_name: &str) -> bool {
    let total_bytes: u64 = info.files.iter().map(|f| f.size).sum();
    eprintln!(
        "\nIncoming offer from \"{peer_name}\" ({}): {} file(s), {}",
        info.peer_id.short_id(),
        info.files.len(),
        format_bytes(total_bytes)
    );
    for file in &info.files {
        eprintln!("  - {} ({})", file.name, format_bytes(file.size));
    }
    match prompt_line("Accept transfer? [y/N]: ") {
        Ok(answer) => matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        Err(_) => false,
    }
}

fn open_mdns(port: Option<u16>) -> Result<MdnsDiscovery, String> {
    match port {
        Some(p) => MdnsDiscovery::new_with_port(p).map_err(|err| err.to_string()),
        None => MdnsDiscovery::new().map_err(|err| err.to_string()),
    }
}

async fn discover_peer_addrs(
    self_id: &DeviceId,
    target_id: &DeviceId,
    mdns_port: Option<u16>,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, String> {
    let discovery = open_mdns(mdns_port)?;
    let mut rx = discovery.browse(self_id).map_err(|err| err.to_string())?;
    let target_hash = device_id_hash(target_id);

    let result = tokio::time::timeout(timeout, async {
        while let Some(event) = rx.recv().await {
            if let DiscoveryEvent::PeerDiscovered(peer) = event
                && peer.device_id_hash == target_hash
            {
                return Ok(peer.addresses);
            }
        }
        Err("mDNS discovery stream closed before peer was found".to_owned())
    })
    .await;

    let _ = discovery.shutdown();
    match result {
        Ok(res) => res,
        Err(_) => Err(format!(
            "timed out after {}s waiting to discover peer on LAN (pass --addr <ip>:<port> to connect directly)",
            timeout.as_secs()
        )),
    }
}

async fn run_pair(
    identity: &DeviceIdentity,
    store: &FilePairedDeviceStore,
    device_name: &str,
    join: Option<SocketAddr>,
    code: Option<String>,
    bind: SocketAddr,
    ttl: u64,
) -> Result<(), String> {
    let config = PairingConfig {
        code_ttl: Duration::from_secs(ttl.max(1)),
        ..PairingConfig::default()
    };

    if let Some(addr) = join {
        let raw_code = match code {
            Some(c) => c,
            None => prompt_line("Enter pairing code (XXX-XXX): ")?,
        };
        let parsed = PairingCode::parse(&raw_code).map_err(|err| err.to_string())?;
        let peer = join_over_tcp(addr, parsed, device_name, config, identity, store)
            .await
            .map_err(|err| err.to_string())?;
        println!(
            "Paired with \"{}\" ({})",
            peer.device_name,
            peer.device_id.short_id()
        );
        return Ok(());
    }

    let server = PairingOfferServer::bind(bind, device_name, config)
        .await
        .map_err(|err| err.to_string())?;
    let local_addr = server.local_addr().map_err(|err| err.to_string())?;
    let display_code = server.display_code().map_err(|err| err.to_string())?;

    println!("PAIR_ADDR={local_addr}");
    println!("PAIR_CODE={display_code}");
    println!(
        "Run on the other device: quicshare-cli pair --join {local_addr} --code {display_code}"
    );
    io::stdout().flush().map_err(|err| err.to_string())?;

    let peer = tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            return Err("pairing cancelled".into());
        }
        res = server.accept_until_paired(identity, store) => res.map_err(|err| err.to_string())?,
    };

    println!(
        "Paired with \"{}\" ({})",
        peer.device_name,
        peer.device_id.short_id()
    );
    Ok(())
}

fn run_devices(store: &FilePairedDeviceStore) -> Result<(), String> {
    let devices = store.list().map_err(|err| err.to_string())?;
    if devices.is_empty() {
        println!("No paired devices.");
        return Ok(());
    }
    for device in devices {
        println!(
            "{}\t{}\t{}",
            device.device_name,
            device.device_id.short_id(),
            device.device_id
        );
    }
    Ok(())
}

fn run_remove(store: &FilePairedDeviceStore, query: &str) -> Result<(), String> {
    let target = resolve_device_query(store, query)?;
    store
        .remove(&target.device_id)
        .map_err(|err| err.to_string())?;
    println!(
        "Removed \"{}\" ({})",
        target.device_name,
        target.device_id.short_id()
    );
    Ok(())
}

fn run_clipboard(
    store: &FilePairedDeviceStore,
    settings_store: &FileClipboardSettingsStore,
    action: ClipboardCommand,
) -> Result<(), String> {
    match action {
        ClipboardCommand::Enable { device } => {
            let target = resolve_device_query(store, &device)?;
            store
                .set_clipboard_sync(&target.device_id, true)
                .map_err(|err| err.to_string())?;
            println!(
                "Enabled clipboard sync for \"{}\" ({})",
                target.device_name,
                target.device_id.short_id()
            );
        }
        ClipboardCommand::Disable { device } => {
            let target = resolve_device_query(store, &device)?;
            store
                .set_clipboard_sync(&target.device_id, false)
                .map_err(|err| err.to_string())?;
            println!(
                "Disabled clipboard sync for \"{}\" ({})",
                target.device_name,
                target.device_id.short_id()
            );
        }
        ClipboardCommand::Pause => {
            let mut settings = settings_store.load().map_err(|err| err.to_string())?;
            settings.global_paused = true;
            settings_store
                .save(&settings)
                .map_err(|err| err.to_string())?;
            println!("Global clipboard sync paused.");
        }
        ClipboardCommand::Resume => {
            let mut settings = settings_store.load().map_err(|err| err.to_string())?;
            settings.global_paused = false;
            settings_store
                .save(&settings)
                .map_err(|err| err.to_string())?;
            println!("Global clipboard sync resumed.");
        }
        ClipboardCommand::Status => {
            let settings = settings_store.load().map_err(|err| err.to_string())?;
            println!(
                "global_paused={} max_inline_bytes={}",
                settings.global_paused, settings.max_inline_bytes
            );
            let devices = store.list().map_err(|err| err.to_string())?;
            if devices.is_empty() {
                println!("No paired devices.");
            } else {
                for device in devices {
                    println!(
                        "{}\t{}\tclipboard_sync={}",
                        device.device_name,
                        device.device_id.short_id(),
                        device.clipboard_sync
                    );
                }
            }
        }
    }
    Ok(())
}

async fn run_send(
    identity: &DeviceIdentity,
    store: Arc<FilePairedDeviceStore>,
    device_query: &str,
    paths: &[PathBuf],
    addr: Option<SocketAddr>,
    mdns_port: Option<u16>,
    discover_timeout: u64,
) -> Result<(), String> {
    let target = resolve_device_query(&*store, device_query)?;
    for path in paths {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|err| format!("cannot access `{}`: {err}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("`{}` is not a regular file", path.display()));
        }
    }

    let addrs = match addr {
        Some(a) => vec![a],
        None => {
            discover_peer_addrs(
                &identity.device_id(),
                &target.device_id,
                mdns_port,
                Duration::from_secs(discover_timeout.max(1)),
            )
            .await?
        }
    };

    let bind_cfg = if addrs.iter().all(|a| a.ip().is_loopback()) {
        if addrs[0].is_ipv4() {
            transport_config_for_bind("127.0.0.1:0".parse().expect("valid loopback v4"))
        } else {
            transport_config_for_bind("[::1]:0".parse().expect("valid loopback v6"))
        }
    } else {
        TransportConfig::default()
    };

    let endpoint = QuicShareEndpoint::bind(identity, store, bind_cfg)
        .await
        .map_err(|err| err.to_string())?;
    let conn = endpoint
        .connect(&target.device_id, &addrs)
        .await
        .map_err(|err| err.to_string())?;

    let (cancel_handle, cancel_rx) = cancel_channel();
    let ctrl_c_handle = cancel_handle.clone();
    let ctrl_c_task = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_c_handle.cancel();
        }
    });

    let (prog_tx, mut prog_rx) = mpsc::channel::<quicshare_core::TransferProgressEvent>(32);
    let prog_task = tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            if ev.total_bytes > 0 {
                let pct = (ev.total_bytes_transferred as f64 / ev.total_bytes as f64) * 100.0;
                eprintln!(
                    "Sending: {pct:.1}% ({} / {})",
                    format_bytes(ev.total_bytes_transferred),
                    format_bytes(ev.total_bytes)
                );
            }
        }
    });

    let start = Instant::now();
    let send_result = send_files(
        &conn,
        paths,
        ProtocolLimits::default(),
        Some(prog_tx),
        cancel_rx,
    )
    .await;
    let elapsed = start.elapsed().as_secs_f64().max(0.000_001);

    ctrl_c_task.abort();
    let _ = prog_task.await;
    conn.close(0u32.into(), b"done");
    endpoint.close().await;

    let summary = send_result.map_err(|err| err.to_string())?;
    let mib_s = (summary.total_bytes_sent as f64 / (1024.0 * 1024.0)) / elapsed;
    println!(
        "Sent {} file(s) to \"{}\" ({} sent, {} resumed) in {:.2}s ({:.2} MiB/s)",
        summary.files_sent,
        target.device_name,
        format_bytes(summary.total_bytes_sent),
        format_bytes(summary.resumed_bytes_skipped),
        elapsed,
        mib_s
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_daemon(
    identity: &DeviceIdentity,
    store: Arc<FilePairedDeviceStore>,
    settings_store: Arc<FileClipboardSettingsStore>,
    out_dir: PathBuf,
    bind: SocketAddr,
    auto_accept: bool,
    clipboard_sync: bool,
    no_mdns: bool,
    mdns_port: Option<u16>,
) -> Result<(), String> {
    tokio::fs::create_dir_all(&out_dir)
        .await
        .map_err(|err| err.to_string())?;

    let limits = ProtocolLimits::default();
    let endpoint = Arc::new(
        QuicShareEndpoint::bind(
            identity,
            Arc::clone(&store),
            transport_config_for_bind(bind),
        )
        .await
        .map_err(|err| err.to_string())?,
    );

    let sockets = endpoint.bound_sockets();
    let primary_socket = sockets
        .iter()
        .find(|s| s.is_ipv4())
        .or_else(|| sockets.first())
        .ok_or_else(|| "endpoint bound no local sockets".to_owned())?;

    println!("DEVICE_ID={}", identity.device_id());
    println!("LISTEN_ADDR={primary_socket}");
    io::stdout().flush().map_err(|err| err.to_string())?;

    let mdns = if no_mdns {
        None
    } else {
        match open_mdns(mdns_port) {
            Ok(daemon) => {
                let port = endpoint.local_port().unwrap_or(primary_socket.port());
                match daemon.advertise(&identity.device_id(), port, &[]) {
                    Ok(fullname) => Some((daemon, fullname)),
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to advertise mDNS service");
                        let _ = daemon.shutdown();
                        None
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to start mDNS daemon; continuing without LAN advertisement");
                None
            }
        }
    };

    let active_peers: Arc<RwLock<HashMap<DeviceId, Connection>>> =
        Arc::new(RwLock::new(HashMap::new()));

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let clipboard_engine = if clipboard_sync {
        Some(Arc::new(ClipboardSyncEngine::new(
            identity.device_id(),
            Arc::new(DesktopClipboard::new()),
            Arc::clone(&store),
            settings_store,
            limits,
        )))
    } else {
        let _ = settings_store;
        None
    };

    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let _clipboard_guard = if let Some(ref engine) = clipboard_engine {
        let (tx, mut rx) = mpsc::channel::<()>(16);
        match DesktopClipboardWatcher::new().start(tx) {
            Ok(guard) => {
                let watch_engine = Arc::clone(engine);
                let watch_peers = Arc::clone(&active_peers);
                tokio::spawn(async move {
                    while rx.recv().await.is_some() {
                        let peers: Vec<(DeviceId, Connection)> = watch_peers
                            .read()
                            .map(|map| map.iter().map(|(id, c)| (*id, c.clone())).collect())
                            .unwrap_or_default();
                        if let Err(err) = watch_engine.on_local_change(&peers).await {
                            tracing::debug!(error = %err, "local clipboard sync skipped");
                        }
                    }
                });
                Some(guard)
            }
            Err(err) => {
                tracing::warn!(error = %err, "clipboard watcher unavailable; continuing receive-only");
                None
            }
        }
    } else {
        None
    };

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (clipboard_sync, settings_store);
    }

    let receiver = Arc::new(TransferReceiver::new(
        &out_dir,
        limits,
        FileCollisionPolicy::Rename,
    ));
    let (cancel_handle, cancel_rx) = cancel_channel();

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                cancel_handle.cancel();
                break;
            }
            accepted = endpoint.accept_connection() => {
                let conn = match accepted {
                    Ok(Some(c)) => c,
                    Ok(None) => break,
                    Err(err) => {
                        tracing::warn!(error = %err, "accept loop error");
                        break;
                    }
                };
                let Ok(peer_id) = device_id_from_endpoint_id(conn.remote_id()) else {
                    continue;
                };
                if let Ok(mut map) = active_peers.write() {
                    map.insert(peer_id, conn.clone());
                }

                let task_receiver = Arc::clone(&receiver);
                let task_store = Arc::clone(&store);
                let task_peers = Arc::clone(&active_peers);
                let task_cancel = cancel_rx.clone();
                #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
                let task_clipboard = clipboard_engine.clone();

                tokio::spawn(async move {
                    loop {
                        let (mut ctrl_send, mut ctrl_recv) = match conn.accept_bi().await {
                            Ok(streams) => streams,
                            Err(_) => break,
                        };
                        let first_msg = match read_control_message(
                            &mut ctrl_recv,
                            limits.max_control_message_bytes,
                        )
                        .await
                        {
                            Ok(Some(msg)) => msg,
                            Ok(None) | Err(_) => break,
                        };

                        match first_msg {
                            ControlMessage::TransferOffer { transfer_id, files } => {
                                let peer_record = task_store.get(&peer_id).ok().flatten();
                                let peer_name = peer_record
                                    .as_ref()
                                    .map(|d| d.device_name.clone())
                                    .unwrap_or_else(|| peer_id.short_id());
                                let peer_auto_accept = auto_accept
                                    || peer_record.as_ref().is_some_and(|d| d.auto_accept);

                                let res = task_receiver
                                    .receive_from_offer(
                                        &conn,
                                        ctrl_send,
                                        ctrl_recv,
                                        peer_id,
                                        transfer_id,
                                        files,
                                        |info| {
                                            if peer_auto_accept {
                                                true
                                            } else {
                                                confirm_incoming_offer(info, &peer_name)
                                            }
                                        },
                                        None,
                                        task_cancel.clone(),
                                    )
                                    .await;

                                match res {
                                    Ok(summary) => {
                                        for file in summary.files {
                                            println!(
                                                "RECEIVED {} -> {} ({} bytes, blake3={})",
                                                file.name,
                                                file.path.display(),
                                                file.size,
                                                short_hash_hex(&file.blake3_hash)
                                            );
                                        }
                                        let _ = io::stdout().flush();
                                    }
                                    Err(quicshare_core::TransferError::StreamClosed)
                                    | Err(quicshare_core::TransferError::StreamIo(_))
                                    | Err(quicshare_core::TransferError::Cancelled) => break,
                                    Err(err) => {
                                        tracing::warn!(
                                            peer = %peer_id.short_id(),
                                            error = %err,
                                            "incoming transfer failed"
                                        );
                                    }
                                }
                            }
                            ControlMessage::ClipboardUpdate {
                                seq,
                                origin_device_id,
                                mime,
                                payload,
                            } => {
                                #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
                                if let Some(ref engine) = task_clipboard {
                                    match engine.handle_incoming_update(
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
                                #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
                                {
                                    let _ = (seq, origin_device_id, mime, payload);
                                }
                            }
                            ControlMessage::Ping => {
                                let _ = write_control_message(
                                    &mut ctrl_send,
                                    &ControlMessage::Pong,
                                    limits.max_control_message_bytes,
                                )
                                .await;
                                let _ = ctrl_send.finish();
                            }
                            _ => {
                                tracing::debug!(peer = %peer_id.short_id(), "ignoring unexpected control message");
                            }
                        }
                    }

                    if let Ok(mut map) = task_peers.write()
                        && map
                            .get(&peer_id)
                            .is_some_and(|c| c.stable_id() == conn.stable_id())
                    {
                        map.remove(&peer_id);
                    }
                });
            }
        }
    }

    if let Some((daemon, fullname)) = mdns {
        let _ = daemon.unregister(&fullname);
        let _ = daemon.shutdown();
    }
    endpoint.close().await;
    Ok(())
}

async fn run() -> Result<(), String> {
    init_tracing();
    let cli = Cli::parse();

    let explicit_data_dir = cli.data_dir.is_some();
    let data_dir = match cli.data_dir {
        Some(dir) => dir,
        None => default_data_dir()?,
    };
    let device_name = resolve_device_name(cli.name)?;
    let store = Arc::new(FilePairedDeviceStore::new(data_dir.join("devices.cbor")));
    let settings_store = Arc::new(FileClipboardSettingsStore::new(
        data_dir.join("clipboard.cbor"),
    ));

    match cli.command {
        Command::Devices => run_devices(&store),
        Command::Remove { device } => run_remove(&store, &device),
        Command::Clipboard { action } => run_clipboard(&store, &settings_store, action),
        Command::Pair {
            join,
            code,
            bind,
            ttl,
        } => {
            let identity = load_identity(&data_dir, explicit_data_dir, cli.key_store)?;
            run_pair(&identity, &store, &device_name, join, code, bind, ttl).await
        }
        Command::Send {
            device,
            paths,
            addr,
            mdns_port,
            discover_timeout,
        } => {
            let identity = load_identity(&data_dir, explicit_data_dir, cli.key_store)?;
            run_send(
                &identity,
                store,
                &device,
                &paths,
                addr,
                mdns_port,
                discover_timeout,
            )
            .await
        }
        Command::Daemon {
            out_dir,
            bind,
            auto_accept,
            clipboard_sync,
            no_mdns,
            mdns_port,
        } => {
            let identity = load_identity(&data_dir, explicit_data_dir, cli.key_store)?;
            let out = out_dir.unwrap_or_else(|| data_dir.join("received"));
            run_daemon(
                &identity,
                store,
                settings_store,
                out,
                bind,
                auto_accept,
                clipboard_sync,
                no_mdns,
                mdns_port,
            )
            .await
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("error: {err}");
        let _ = banner();
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quicshare_core::MemoryPairedDeviceStore;

    #[test]
    fn banner_includes_name_and_core_version() {
        let text = banner();
        assert!(text.contains("quicshare-cli"));
        assert!(text.contains(quicshare_core::version()));
    }

    #[test]
    fn cli_parses_all_subcommands() {
        assert!(Cli::try_parse_from(["quicshare-cli", "devices"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "pair"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "quicshare-cli",
                "pair",
                "--join",
                "127.0.0.1:4500",
                "--code",
                "123-456"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["quicshare-cli", "send", "Laptop", "a.txt", "b.txt"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "quicshare-cli",
                "daemon",
                "--auto-accept",
                "--clipboard-sync"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["quicshare-cli", "clipboard", "enable", "Laptop"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "clipboard", "disable", "Laptop"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "clipboard", "pause"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "clipboard", "resume"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "clipboard", "status"]).is_ok());
        assert!(Cli::try_parse_from(["quicshare-cli", "remove", "Laptop"]).is_ok());
    }

    #[test]
    fn resolve_device_query_matches_name_prefix_and_full_id() {
        let store = MemoryPairedDeviceStore::new();
        let id_a = DeviceIdentity::generate().expect("id a").device_id();
        let id_b = DeviceIdentity::generate().expect("id b").device_id();
        store
            .add(PairedDevice::new(id_a, "Alice Laptop", 1).expect("a"))
            .expect("add a");
        store
            .add(PairedDevice::new(id_b, "Bob Phone", 2).expect("b"))
            .expect("add b");

        assert_eq!(
            resolve_device_query(&store, "alice laptop")
                .expect("by name")
                .device_id,
            id_a
        );
        assert_eq!(
            resolve_device_query(&store, &id_b.to_hex())
                .expect("by full id")
                .device_id,
            id_b
        );
        assert_eq!(
            resolve_device_query(&store, &id_a.short_id())
                .expect("by short id")
                .device_id,
            id_a
        );
        assert!(resolve_device_query(&store, "unknown").is_err());
    }
}
