use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use quicshare_core::{
    BackoffPolicy, ConnectionEvent, ConnectionManager, DeviceIdentity, DiscoveredPeer,
    DiscoveryEvent, MdnsDiscovery, MemoryPairedDeviceStore, PairedDevice, PairedDeviceStore,
    PairingCode, PairingConfig, PairingOffer, QuicShareEndpoint, TransportConfig,
    device_id_from_endpoint_id, device_id_hash, pair_in_process,
};
use tokio::sync::mpsc;

const TEST_TIMEOUT: Duration = Duration::from_secs(15);

fn loopback_config() -> TransportConfig {
    TransportConfig {
        bind_addr_v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        bind_addr_v6: None,
        relay_url: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_peers_connect_and_verify_no_relay_mode() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        let store_b = Arc::new(MemoryPairedDeviceStore::new());

        let mut offer = PairingOffer::new("Alice", PairingConfig::default()).expect("offer");
        let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
        pair_in_process(&mut offer, &id_a, &*store_a, code, "Bob", &id_b, &*store_b).expect("pair");

        let ep_a = QuicShareEndpoint::bind(&id_a, store_a, loopback_config())
            .await
            .expect("bind a");
        let ep_b = QuicShareEndpoint::bind(&id_b, store_b, loopback_config())
            .await
            .expect("bind b");

        // ADR 0002 guardrail: public relays must be disabled by default.
        assert!(ep_a.endpoint_addr().relay_urls().next().is_none());
        assert!(ep_b.endpoint_addr().relay_urls().next().is_none());

        let b_addrs = ep_b.bound_sockets();
        assert!(!b_addrs.is_empty());

        let accept_task = tokio::spawn(async move {
            let conn = ep_b
                .accept_connection()
                .await
                .expect("accept ok")
                .expect("connection");
            assert_eq!(
                device_id_from_endpoint_id(conn.remote_id()).expect("id"),
                id_a.device_id()
            );

            let (mut send, mut recv) = conn.accept_bi().await.expect("accept bi");
            let data = recv.read_to_end(1024).await.expect("read");
            send.write_all(&data).await.expect("echo write");
            send.finish().expect("echo finish");
            // Wait until peer has finished reading or closed the connection.
            let _ = conn.closed().await;
            ep_b.close().await;
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect a->b");
        assert_eq!(
            device_id_from_endpoint_id(conn_a.remote_id()).expect("id"),
            id_b.device_id()
        );

        let (mut send, mut recv) = conn_a.open_bi().await.expect("open bi");
        send.write_all(b"hello quicshare").await.expect("write");
        send.finish().expect("finish");
        let echoed = recv.read_to_end(1024).await.expect("read echo");
        assert_eq!(echoed, b"hello quicshare");
        conn_a.close(0u32.into(), b"done");

        accept_task.await.expect("accept task");
        ep_a.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unpaired_peer_is_rejected_at_handshake() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let id_a = DeviceIdentity::generate().expect("id a");
        let id_stranger = DeviceIdentity::generate().expect("id stranger");

        // A does NOT know stranger.
        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        // Stranger pretends to know A so stranger's before_connect allows dialing A,
        // forcing A's after_handshake hook to enforce the allowlist.
        let store_stranger = Arc::new(MemoryPairedDeviceStore::new());
        store_stranger
            .add(PairedDevice::new(id_a.device_id(), "Alice", 1).expect("device"))
            .expect("add a");

        let ep_a = Arc::new(
            QuicShareEndpoint::bind(&id_a, store_a, loopback_config())
                .await
                .expect("bind a"),
        );
        let ep_stranger = QuicShareEndpoint::bind(&id_stranger, store_stranger, loopback_config())
            .await
            .expect("bind stranger");

        let a_addrs = ep_a.bound_sockets();
        let stranger_addrs = ep_stranger.bound_sockets();

        // Outgoing dial from A to unpaired stranger must be blocked by before_connect.
        assert!(
            ep_a.connect(&id_stranger.device_id(), &stranger_addrs)
                .await
                .is_err()
        );

        let ep_a_accept = Arc::clone(&ep_a);
        let accept_res = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_millis(750), ep_a_accept.accept_connection()).await
        });

        let connect_outcome = ep_stranger.connect(&id_a.device_id(), &a_addrs).await;
        match connect_outcome {
            Err(_) => {
                // Rejected directly during handshake — expected.
            }
            Ok(conn) => {
                // If the client side received the handshake before the close frame arrived,
                // opening/reading must immediately fail because A rejected it in after_handshake.
                let closed_err = tokio::time::timeout(Duration::from_secs(2), conn.closed())
                    .await
                    .expect("stranger connection must be closed by A");
                let _ = closed_err;
            }
        }

        // A must NEVER yield the unpaired peer from accept_connection().
        let accept_timeout = accept_res.await.expect("accept task join");
        assert!(
            accept_timeout.is_err(),
            "accept_connection must never return an unpaired peer"
        );

        ep_stranger.close().await;
        ep_a.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_manager_auto_connects_on_discovery_and_reconnects_with_backoff() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let id_stranger = DeviceIdentity::generate().expect("id stranger");

        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        let store_b = Arc::new(MemoryPairedDeviceStore::new());
        let mut offer = PairingOffer::new("Alice", PairingConfig::default()).expect("offer");
        let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
        pair_in_process(&mut offer, &id_a, &*store_a, code, "Bob", &id_b, &*store_b).expect("pair");

        let ep_a = Arc::new(
            QuicShareEndpoint::bind(&id_a, Arc::clone(&store_a), loopback_config())
                .await
                .expect("bind a"),
        );
        let ep_b = Arc::new(
            QuicShareEndpoint::bind(&id_b, Arc::clone(&store_b), loopback_config())
                .await
                .expect("bind b"),
        );

        let backoff = BackoffPolicy {
            initial: Duration::from_millis(50),
            max: Duration::from_millis(200),
            multiplier: 2,
        };
        let mgr_a = ConnectionManager::new(Arc::clone(&ep_a), store_a, backoff);
        let mgr_b = ConnectionManager::new(Arc::clone(&ep_b), store_b, backoff);
        let mut events_a = mgr_a.subscribe();
        let mut events_b = mgr_b.subscribe();

        let (disc_tx_a, disc_rx_a) = mpsc::channel(16);
        let (_disc_tx_b, disc_rx_b) = mpsc::channel(16);
        let handle_a = mgr_a.start(disc_rx_a);
        let handle_b = mgr_b.start(disc_rx_b);

        // Unpaired discovery event must be ignored.
        disc_tx_a
            .send(DiscoveryEvent::PeerDiscovered(DiscoveredPeer {
                device_id_hash: device_id_hash(&id_stranger.device_id()),
                addresses: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 49999)],
                instance_fullname: "qs-stranger._quicshare._udp.local.".into(),
            }))
            .await
            .expect("send stranger");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(mgr_a.connected_peers().is_empty());

        // Paired discovery event triggers automatic connection.
        disc_tx_a
            .send(DiscoveryEvent::PeerDiscovered(DiscoveredPeer {
                device_id_hash: device_id_hash(&id_b.device_id()),
                addresses: ep_b.bound_sockets(),
                instance_fullname: "qs-bob._quicshare._udp.local.".into(),
            }))
            .await
            .expect("send bob");

        wait_for_connected(&mut events_a, id_b.device_id()).await;
        wait_for_connected(&mut events_b, id_a.device_id()).await;

        // Close connection from B's side and verify A detects disconnect and reconnects.
        let conn_on_b = mgr_b
            .get_connection(&id_a.device_id())
            .expect("b has connection to a");
        conn_on_b.close(0u32.into(), b"simulated drop");

        wait_for_disconnected(&mut events_a, id_b.device_id()).await;
        wait_for_connected(&mut events_a, id_b.device_id()).await;

        handle_a.shutdown().await;
        handle_b.shutdown().await;
    })
    .await
    .expect("test timed out");
}

async fn wait_for_connected(
    events: &mut tokio::sync::broadcast::Receiver<ConnectionEvent>,
    target: quicshare_core::DeviceId,
) {
    loop {
        if let Ok(ConnectionEvent::Connected { device_id, .. }) = events.recv().await
            && device_id == target
        {
            return;
        }
    }
}

async fn wait_for_disconnected(
    events: &mut tokio::sync::broadcast::Receiver<ConnectionEvent>,
    target: quicshare_core::DeviceId,
) {
    loop {
        if let Ok(ConnectionEvent::Disconnected { device_id }) = events.recv().await
            && device_id == target
        {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mdns_advertise_and_browse_lifecycle() {
    let id = DeviceIdentity::generate().expect("id").device_id();
    let other_id = DeviceIdentity::generate().expect("other id").device_id();

    let discovery = match MdnsDiscovery::new_with_port(15353) {
        Ok(d) => d,
        Err(_) => return, // Skip cleanly if runner disallows binding multicast test port.
    };

    let fullname = discovery
        .advertise(&id, 42424, &[IpAddr::V4(Ipv4Addr::LOCALHOST)])
        .expect("advertise");
    let rx = discovery.browse(&other_id).expect("browse");
    drop(rx);

    discovery.unregister(&fullname).expect("unregister");
    discovery.shutdown().expect("shutdown");
}
