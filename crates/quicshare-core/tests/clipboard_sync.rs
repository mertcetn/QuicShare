use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use quicshare_core::{
    ClipboardContent, ClipboardEventSource, ClipboardRead, ClipboardSettings,
    ClipboardSettingsStore, ClipboardSyncEngine, ClipboardSyncEvent, Connection, ControlMessage,
    DeviceId, DeviceIdentity, FileClipboardSettingsStore, FileCollisionPolicy,
    FilePairedDeviceStore, MemoryClipboardSettingsStore, MemoryPairedDeviceStore, MockClipboard,
    PairedDevice, PairedDeviceStore, PairingCode, PairingConfig, PairingOffer, ProtocolLimits,
    QuicShareEndpoint, TransferReceiver, TransportConfig, cancel_channel, encode_rgba_to_png,
    pair_in_process, read_control_message,
};
use tokio::sync::mpsc;

const TEST_TIMEOUT: Duration = Duration::from_secs(20);

fn loopback_config() -> TransportConfig {
    TransportConfig {
        bind_addr_v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        bind_addr_v6: None,
        relay_url: None,
    }
}

struct MeshNode {
    id: DeviceId,
    clipboard: MockClipboard,
    engine: Arc<
        ClipboardSyncEngine<MockClipboard, MemoryPairedDeviceStore, MemoryClipboardSettingsStore>,
    >,
    peers: Arc<RwLock<HashMap<DeviceId, Connection>>>,
    endpoint: Arc<QuicShareEndpoint>,
    _watch_guard: quicshare_core::ClipboardWatchGuard,
}

async fn setup_mesh_node(
    identity: &DeviceIdentity,
    store: Arc<MemoryPairedDeviceStore>,
) -> MeshNode {
    let limits = ProtocolLimits::default();
    let endpoint = Arc::new(
        QuicShareEndpoint::bind(identity, Arc::clone(&store), loopback_config())
            .await
            .expect("bind endpoint"),
    );
    let clipboard = MockClipboard::new();
    let settings = Arc::new(MemoryClipboardSettingsStore::new(
        ClipboardSettings::default(),
    ));
    let engine = Arc::new(ClipboardSyncEngine::new(
        identity.device_id(),
        Arc::new(clipboard.clone()),
        store,
        settings,
        limits,
    ));
    let peers: Arc<RwLock<HashMap<DeviceId, Connection>>> = Arc::new(RwLock::new(HashMap::new()));

    let (notify_tx, mut notify_rx) = mpsc::channel::<()>(32);
    let watch_guard = clipboard.start(notify_tx).expect("start watcher");

    let watch_engine = Arc::clone(&engine);
    let watch_peers = Arc::clone(&peers);
    tokio::spawn(async move {
        while notify_rx.recv().await.is_some() {
            let snapshot: Vec<(DeviceId, Connection)> = watch_peers
                .read()
                .map(|m| m.iter().map(|(k, v)| (*k, v.clone())).collect())
                .unwrap_or_default();
            let _ = watch_engine.on_local_change(&snapshot).await;
        }
    });

    MeshNode {
        id: identity.device_id(),
        clipboard,
        engine,
        peers,
        endpoint,
        _watch_guard: watch_guard,
    }
}

fn spawn_peer_reader(
    conn: Connection,
    peer_id: DeviceId,
    engine: Arc<
        ClipboardSyncEngine<MockClipboard, MemoryPairedDeviceStore, MemoryClipboardSettingsStore>,
    >,
) {
    tokio::spawn(async move {
        let max_bytes = ProtocolLimits::default().max_control_message_bytes;
        while let Ok((_send, mut recv)) = conn.accept_bi().await {
            if let Ok(Some(ControlMessage::ClipboardUpdate {
                seq,
                origin_device_id,
                mime,
                payload,
            })) = read_control_message(&mut recv, max_bytes).await
            {
                let _ =
                    engine.handle_incoming_update(peer_id, seq, origin_device_id, &mime, payload);
            }
        }
    });
}

fn spawn_accept_loop(node: &MeshNode) {
    let ep = Arc::clone(&node.endpoint);
    let engine = Arc::clone(&node.engine);
    let peers = Arc::clone(&node.peers);
    tokio::spawn(async move {
        while let Ok(Some(conn)) = ep.accept_connection().await {
            let Ok(peer_id) = quicshare_core::device_id_from_endpoint_id(conn.remote_id()) else {
                continue;
            };
            if let Ok(mut map) = peers.write() {
                map.insert(peer_id, conn.clone());
            }
            spawn_peer_reader(conn, peer_id, Arc::clone(&engine));
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_devices_sync_text_and_png_within_one_second_with_no_echo_loops() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let id_c = DeviceIdentity::generate().expect("id c");

        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        let store_b = Arc::new(MemoryPairedDeviceStore::new());
        let store_c = Arc::new(MemoryPairedDeviceStore::new());

        // Pair full 3-device mesh and enable clipboard sync on every edge.
        for (x_id, x_store, y_id, y_store, x_name, y_name) in [
            (&id_a, &store_a, &id_b, &store_b, "A", "B"),
            (&id_a, &store_a, &id_c, &store_c, "A", "C"),
            (&id_b, &store_b, &id_c, &store_c, "B", "C"),
        ] {
            let mut offer = PairingOffer::new(x_name, PairingConfig::default()).expect("offer");
            let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
            pair_in_process(&mut offer, x_id, &**x_store, code, y_name, y_id, &**y_store)
                .expect("pair");
            x_store
                .set_clipboard_sync(&y_id.device_id(), true)
                .expect("enable x->y");
            y_store
                .set_clipboard_sync(&x_id.device_id(), true)
                .expect("enable y->x");
        }

        let node_a = setup_mesh_node(&id_a, store_a).await;
        let node_b = setup_mesh_node(&id_b, store_b).await;
        let node_c = setup_mesh_node(&id_c, store_c).await;

        spawn_accept_loop(&node_a);
        spawn_accept_loop(&node_b);
        spawn_accept_loop(&node_c);

        // Connect full mesh: A->B, A->C, B->C.
        let conn_ab = node_a
            .endpoint
            .connect(&node_b.id, &node_b.endpoint.bound_sockets())
            .await
            .expect("a->b");
        let conn_ac = node_a
            .endpoint
            .connect(&node_c.id, &node_c.endpoint.bound_sockets())
            .await
            .expect("a->c");
        let conn_bc = node_b
            .endpoint
            .connect(&node_c.id, &node_c.endpoint.bound_sockets())
            .await
            .expect("b->c");
        spawn_peer_reader(conn_ab.clone(), node_b.id, Arc::clone(&node_a.engine));
        spawn_peer_reader(conn_ac.clone(), node_c.id, Arc::clone(&node_a.engine));
        spawn_peer_reader(conn_bc.clone(), node_c.id, Arc::clone(&node_b.engine));
        node_a
            .peers
            .write()
            .expect("lock")
            .insert(node_b.id, conn_ab);
        node_a
            .peers
            .write()
            .expect("lock")
            .insert(node_c.id, conn_ac);
        node_b
            .peers
            .write()
            .expect("lock")
            .insert(node_c.id, conn_bc);

        // Wait briefly for accept loops to record reverse connections.
        tokio::time::sleep(Duration::from_millis(100)).await;

        // 1. Copy text on A -> appears on B and C within 1 second with no echo loops.
        let text = ClipboardContent::Text("hello from A".into());
        let start = Instant::now();
        node_a
            .clipboard
            .set_user_copy(ClipboardRead::Content(text.clone()));

        while node_b.clipboard.current() != ClipboardRead::Content(text.clone())
            || node_c.clipboard.current() != ClipboardRead::Content(text.clone())
        {
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "text sync exceeded 1s budget"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // Wait for any hypothetical echo storm to settle.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(node_a.clipboard.remote_write_count(), 0);
        assert_eq!(node_b.clipboard.remote_write_count(), 1);
        assert_eq!(node_c.clipboard.remote_write_count(), 1);

        // 2. Copy PNG image on B -> appears on A and C within 1 second with no echo loops.
        let rgba = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let png = encode_rgba_to_png(2, 2, &rgba).expect("encode png");
        let img = ClipboardContent::Png(png);
        let start = Instant::now();
        node_b
            .clipboard
            .set_user_copy(ClipboardRead::Content(img.clone()));

        while node_a.clipboard.current() != ClipboardRead::Content(img.clone())
            || node_c.clipboard.current() != ClipboardRead::Content(img.clone())
        {
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "PNG sync exceeded 1s budget"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(node_a.clipboard.remote_write_count(), 1);
        assert_eq!(node_b.clipboard.remote_write_count(), 1);
        assert_eq!(node_c.clipboard.remote_write_count(), 2);

        node_a.endpoint.close().await;
        node_b.endpoint.close().await;
        node_c.endpoint.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_device_toggle_and_global_pause_persisted_and_enforced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dev_path = dir.path().join("devices.cbor");
    let cfg_path = dir.path().join("clipboard.cbor");

    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store = Arc::new(FilePairedDeviceStore::new(&dev_path));
    let settings_store = Arc::new(FileClipboardSettingsStore::new(&cfg_path));
    store
        .add(PairedDevice::new(id_b.device_id(), "Bob", 1).expect("bob"))
        .expect("add bob");

    let mock = MockClipboard::new();
    let engine = ClipboardSyncEngine::new(
        id_a.device_id(),
        Arc::new(mock.clone()),
        Arc::clone(&store),
        Arc::clone(&settings_store),
        ProtocolLimits::default(),
    );

    // Disabled by default: incoming update from B must be ignored.
    let applied = engine
        .handle_incoming_update(
            id_b.device_id(),
            1,
            id_b.device_id(),
            "text/plain",
            quicshare_core::ClipboardPayload::Inline(b"blocked".to_vec()),
        )
        .expect("handle disabled");
    assert!(!applied);
    assert_eq!(mock.current(), ClipboardRead::Empty);

    // Enable for B, verify persistence across reload, then pause globally.
    assert!(
        engine
            .set_device_enabled(&id_b.device_id(), true)
            .expect("enable")
    );
    assert!(
        FilePairedDeviceStore::new(&dev_path)
            .get(&id_b.device_id())
            .expect("reload")
            .expect("bob")
            .clipboard_sync
    );

    engine.set_global_paused(true).expect("pause");
    assert!(
        FileClipboardSettingsStore::new(&cfg_path)
            .load()
            .expect("reload settings")
            .global_paused
    );
    assert!(
        !engine
            .handle_incoming_update(
                id_b.device_id(),
                2,
                id_b.device_id(),
                "text/plain",
                quicshare_core::ClipboardPayload::Inline(b"while paused".to_vec()),
            )
            .expect("handle paused")
    );

    // Resume: now incoming update applies cleanly.
    engine.set_global_paused(false).expect("resume");
    assert!(
        engine
            .handle_incoming_update(
                id_b.device_id(),
                3,
                id_b.device_id(),
                "text/plain",
                quicshare_core::ClipboardPayload::Inline(b"allowed".to_vec()),
            )
            .expect("handle resumed")
    );
    assert_eq!(
        mock.current(),
        ClipboardRead::Content(ClipboardContent::Text("allowed".into()))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concealed_clipboard_content_is_never_synced() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let store = Arc::new(MemoryPairedDeviceStore::new());
    let settings = Arc::new(MemoryClipboardSettingsStore::new(
        ClipboardSettings::default(),
    ));
    let mock = MockClipboard::new();
    mock.set_user_copy(ClipboardRead::Concealed);

    let engine = ClipboardSyncEngine::new(
        id_a.device_id(),
        Arc::new(mock),
        store,
        settings,
        ProtocolLimits::default(),
    );
    let mut events = engine.subscribe();
    engine.on_local_change(&[]).await.expect("on local change");

    assert_eq!(
        events.recv().await.expect("event"),
        ClipboardSyncEvent::SkippedConcealed
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_clipboard_content_is_offered_as_transfer() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let dst_dir = dir.path().join("received");

        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        let store_b = Arc::new(MemoryPairedDeviceStore::new());

        let mut offer = PairingOffer::new("Alice", PairingConfig::default()).expect("offer");
        let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
        pair_in_process(&mut offer, &id_a, &*store_a, code, "Bob", &id_b, &*store_b).expect("pair");
        store_a
            .set_clipboard_sync(&id_b.device_id(), true)
            .expect("enable sync");

        let ep_a = QuicShareEndpoint::bind(&id_a, Arc::clone(&store_a), loopback_config())
            .await
            .expect("bind a");
        let ep_b = QuicShareEndpoint::bind(&id_b, Arc::clone(&store_b), loopback_config())
            .await
            .expect("bind b");
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits::default();
        let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);

        let peer_a_id = id_a.device_id();
        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let summary = receiver
                .receive_one(&conn_b, peer_a_id, |_| true, None, cancel_channel().1)
                .await
                .expect("receive oversized clipboard transfer");
            let _ = conn_b.closed().await;
            ep_b.close().await;
            summary
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");

        let mock_a = MockClipboard::new();
        let big_text = "x".repeat(4096);
        mock_a.set_user_copy(ClipboardRead::Content(ClipboardContent::Text(
            big_text.clone(),
        )));

        let settings = Arc::new(MemoryClipboardSettingsStore::new(ClipboardSettings {
            global_paused: false,
            max_inline_bytes: 512,
        }));
        let engine_a = ClipboardSyncEngine::new(
            id_a.device_id(),
            Arc::new(mock_a),
            store_a,
            settings,
            limits,
        );
        let mut events = engine_a.subscribe();

        engine_a
            .on_local_change(&[(id_b.device_id(), conn_a.clone())])
            .await
            .expect("on local change oversized");
        conn_a.close(0u32.into(), b"done");

        let ev = events.recv().await.expect("event");
        assert!(matches!(
            ev,
            ClipboardSyncEvent::OversizedOfferedAsTransfer {
                byte_len: 4096,
                peer_count: 1,
                ..
            }
        ));

        let summary = accept_task.await.expect("join");
        assert_eq!(summary.files.len(), 1);
        assert_eq!(summary.files[0].name, "clipboard-1.txt");
        assert_eq!(
            fs::read_to_string(&summary.files[0].path).expect("read"),
            big_text
        );
        ep_a.close().await;
    })
    .await
    .expect("test timed out");
}
