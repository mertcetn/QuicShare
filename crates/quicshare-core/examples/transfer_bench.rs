use std::fs;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Instant;

use quicshare_core::{
    DEFAULT_CHUNK_SIZE, DeviceIdentity, FileCollisionPolicy, MemoryPairedDeviceStore, PairingCode,
    PairingConfig, PairingOffer, ProtocolLimits, QuicShareEndpoint, TransferReceiver,
    TransportConfig, cancel_channel, hash_file_streaming, pair_in_process, send_files,
};

fn loopback_config() -> TransportConfig {
    TransportConfig {
        bind_addr_v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        bind_addr_v6: None,
        relay_url: None,
    }
}

#[tokio::main]
async fn main() {
    let size_mib: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(2048);
    let total_bytes = size_mib * 1024 * 1024;

    let temp_dir = tempfile::tempdir().expect("create temp dir");
    let src_path = temp_dir.path().join("bench_payload.bin");
    let dst_dir = temp_dir.path().join("received");

    // Generate test file using a constant 256 KiB buffer.
    let gen_start = Instant::now();
    {
        let mut file = fs::File::create(&src_path).expect("create bench file");
        let buf = vec![0xA5u8; DEFAULT_CHUNK_SIZE];
        let mut written = 0u64;
        while written < total_bytes {
            let chunk = ((total_bytes - written) as usize).min(buf.len());
            file.write_all(&buf[..chunk]).expect("write chunk");
            written += chunk as u64;
        }
        file.sync_all().expect("sync bench file");
    }
    println!(
        "Generated {size_mib} MiB file in {:.2}s (chunk buffer: {} KiB)",
        gen_start.elapsed().as_secs_f64(),
        DEFAULT_CHUNK_SIZE / 1024
    );

    let (_, expected_hash) = hash_file_streaming(&src_path).await.expect("hash src");

    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = Arc::new(MemoryPairedDeviceStore::new());
    let store_b = Arc::new(MemoryPairedDeviceStore::new());
    let mut offer = PairingOffer::new("BenchA", PairingConfig::default()).expect("offer");
    let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
    pair_in_process(
        &mut offer, &id_a, &*store_a, code, "BenchB", &id_b, &*store_b,
    )
    .expect("pair");

    let ep_a = QuicShareEndpoint::bind(&id_a, store_a, loopback_config())
        .await
        .expect("bind a");
    let ep_b = QuicShareEndpoint::bind(&id_b, store_b, loopback_config())
        .await
        .expect("bind b");
    let b_addrs = ep_b.bound_sockets();
    let limits = ProtocolLimits::default();
    let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Overwrite);

    let accept_task = tokio::spawn(async move {
        let conn_b = ep_b
            .accept_connection()
            .await
            .expect("accept")
            .expect("conn");
        let summary = receiver
            .receive_one(
                &conn_b,
                id_a.device_id(),
                |_| true,
                None,
                cancel_channel().1,
            )
            .await
            .expect("receive");
        let _ = conn_b.closed().await;
        ep_b.close().await;
        summary
    });

    let conn_a = ep_a
        .connect(&id_b.device_id(), &b_addrs)
        .await
        .expect("connect");

    let transfer_start = Instant::now();
    let send_summary = send_files(&conn_a, &[src_path], limits, None, cancel_channel().1)
        .await
        .expect("send");
    let elapsed = transfer_start.elapsed();
    conn_a.close(0u32.into(), b"done");

    let recv_summary = accept_task.await.expect("join receiver");
    ep_a.close().await;

    assert_eq!(recv_summary.files[0].blake3_hash, expected_hash);
    assert_eq!(send_summary.total_bytes_sent, total_bytes);

    let seconds = elapsed.as_secs_f64();
    let mib_per_sec = (size_mib as f64) / seconds;
    let mbps = (total_bytes as f64 * 8.0) / seconds / 1_000_000.0;
    println!(
        "Transferred {size_mib} MiB in {seconds:.2}s | {mib_per_sec:.2} MiB/s ({mbps:.2} Mbps) | BLAKE3 verified: OK"
    );
}
