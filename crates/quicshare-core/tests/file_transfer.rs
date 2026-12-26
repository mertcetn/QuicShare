use std::fs;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use quicshare_core::{
    ControlMessage, DeviceIdentity, FileCollisionPolicy, FileMetadata, MemoryPairedDeviceStore,
    PairingCode, PairingConfig, PairingOffer, ProtocolLimits, QuicShareEndpoint, TransferError,
    TransferId, TransferReceiver, TransportConfig, cancel_channel, hash_file_streaming,
    pair_in_process, read_control_message, resume_part_path, send_files, write_control_message,
};
use tokio::sync::mpsc;

const TEST_TIMEOUT: Duration = Duration::from_secs(30);

fn loopback_config() -> TransportConfig {
    TransportConfig {
        bind_addr_v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        bind_addr_v6: None,
        relay_url: None,
    }
}

fn write_deterministic_file(path: &Path, size: usize, seed: u8) {
    let mut file = fs::File::create(path).expect("create file");
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0usize;
    while written < size {
        let len = (size - written).min(buf.len());
        for (i, byte) in buf[..len].iter_mut().enumerate() {
            *byte = seed
                .wrapping_add(((written + i) % 251) as u8)
                .wrapping_mul(31);
        }
        file.write_all(&buf[..len]).expect("write chunk");
        written += len;
    }
    file.sync_all().expect("sync");
}

async fn setup_paired_endpoints() -> (
    DeviceIdentity,
    DeviceIdentity,
    QuicShareEndpoint,
    QuicShareEndpoint,
) {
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
    (id_a, id_b, ep_a, ep_b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_file_transfer_verifies_blake3_and_atomic_rename() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).expect("mkdir src");

        let p_large = src_dir.join("large.bin");
        let p_empty = src_dir.join("empty.txt");
        let p_small = src_dir.join("hello.txt");
        write_deterministic_file(&p_large, 8 * 1024 * 1024, 7);
        fs::write(&p_empty, b"").expect("empty");
        fs::write(&p_small, b"quicshare phase 3").expect("small");

        let (_, expected_large_hash) = hash_file_streaming(&p_large).await.expect("hash large");
        let (_, expected_empty_hash) = hash_file_streaming(&p_empty).await.expect("hash empty");
        let (_, expected_small_hash) = hash_file_streaming(&p_small).await.expect("hash small");

        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits::default();
        let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);

        let (prog_tx, mut prog_rx) = mpsc::channel(64);
        let (_, cancel_send_rx) = cancel_channel();
        let (_, cancel_recv_rx) = cancel_channel();

        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let summary = receiver
                .receive_one(&conn_b, id_a.device_id(), |_| true, None, cancel_recv_rx)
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
        let send_summary = send_files(
            &conn_a,
            &[p_large, p_empty, p_small],
            limits,
            Some(prog_tx),
            cancel_send_rx,
        )
        .await
        .expect("send");
        conn_a.close(0u32.into(), b"done");
        let recv_summary = accept_task.await.expect("join");
        ep_a.close().await;

        assert_eq!(send_summary.files_sent, 3);
        assert_eq!(send_summary.resumed_bytes_skipped, 0);
        assert_eq!(recv_summary.files.len(), 3);
        assert_eq!(recv_summary.files[0].blake3_hash, expected_large_hash);
        assert_eq!(recv_summary.files[1].blake3_hash, expected_empty_hash);
        assert_eq!(recv_summary.files[2].blake3_hash, expected_small_hash);
        assert!(
            prog_rx.try_recv().is_ok(),
            "expected at least one progress event"
        );

        // Ensure no `.part` files remain in destination directory.
        for entry in fs::read_dir(&dst_dir).expect("read dst") {
            let name = entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned();
            assert!(!name.ends_with(".part"), "leftover partial file: {name}");
        }
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupt_mid_transfer_and_resume_on_new_connection() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        fs::create_dir_all(&src_dir).expect("mkdir src");

        let file_size = 6 * 1024 * 1024usize;
        let src_path = src_dir.join("resume_me.bin");
        write_deterministic_file(&src_path, file_size, 19);
        let (expected_len, expected_hash) =
            hash_file_streaming(&src_path).await.expect("hash source");

        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let ep_b = Arc::new(ep_b);
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits {
            chunk_size: 64 * 1024,
            ..ProtocolLimits::default()
        };

        // Pre-seed a valid 2 MiB `.part` file simulating an interrupted previous transfer.
        // Using deterministic interruption guarantees no race where loopback finishes 6 MiB in 2ms.
        fs::create_dir_all(&dst_dir).expect("mkdir dst");
        let part_path = resume_part_path(
            &dst_dir,
            &id_a.device_id(),
            "resume_me.bin",
            expected_len,
            Some(&expected_hash),
        );
        let partial_bytes = 2 * 1024 * 1024usize;
        let mut src_file = fs::read(&src_path).expect("read src");
        src_file.truncate(partial_bytes);
        fs::write(&part_path, &src_file).expect("seed part");

        // Test live cancellation path returns Cancelled cleanly without hanging.
        let (cancel_handle, cancel_rx) = cancel_channel();
        cancel_handle.cancel();
        let ep_b_cancel = Arc::clone(&ep_b);
        let cancel_accept = tokio::spawn(async move {
            let conn_b = ep_b_cancel
                .accept_connection()
                .await
                .expect("accept cancel")
                .expect("conn cancel");
            let _ = conn_b.closed().await;
        });
        let conn_cancel = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect cancel");
        let cancel_res = send_files(
            &conn_cancel,
            std::slice::from_ref(&src_path),
            limits,
            None,
            cancel_rx,
        )
        .await;
        assert!(matches!(cancel_res, Err(TransferError::Cancelled)));
        conn_cancel.close(0u32.into(), b"cancel-check");
        cancel_accept.await.expect("cancel accept join");

        // Resume transfer on a fresh connection starting from the 2 MiB partial file.
        let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);
        let ep_b_accept = Arc::clone(&ep_b);
        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b_accept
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
                .expect("resume receive");
            let _ = conn_b.closed().await;
            summary
        });

        let conn_resume = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect resume");
        let send_summary = send_files(&conn_resume, &[src_path], limits, None, cancel_channel().1)
            .await
            .expect("resume send");
        conn_resume.close(0u32.into(), b"done");

        let recv_summary = accept_task.await.expect("join");
        assert_eq!(send_summary.resumed_bytes_skipped, partial_bytes as u64);
        assert_eq!(
            send_summary.total_bytes_sent,
            expected_len - partial_bytes as u64
        );
        assert_eq!(recv_summary.files[0].resumed_from, partial_bytes as u64);
        assert_eq!(recv_summary.files[0].blake3_hash, expected_hash);
        assert_eq!(recv_summary.files[0].size, expected_len);
        assert!(
            !part_path.exists(),
            ".part file must be removed after rename"
        );

        let final_bytes = fs::read(&recv_summary.files[0].path).expect("read final");
        assert_eq!(final_bytes.len(), file_size);

        ep_a.close().await;
        ep_b.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malicious_filenames_and_oversized_offers_are_rejected_over_wire() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let dst_dir = dir.path().join("dst");
        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let peer_a_id = id_a.device_id();
        let ep_b = Arc::new(ep_b);
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits {
            max_files_per_offer: 2,
            ..ProtocolLimits::default()
        };

        let bad_offers = vec![
            vec![FileMetadata {
                name: "../escape.txt".into(),
                size: 5,
                blake3_hash: None,
            }],
            vec![FileMetadata {
                name: "CON.txt".into(),
                size: 5,
                blake3_hash: None,
            }],
            vec![
                FileMetadata {
                    name: "a.txt".into(),
                    size: 1,
                    blake3_hash: None,
                },
                FileMetadata {
                    name: "b.txt".into(),
                    size: 1,
                    blake3_hash: None,
                },
                FileMetadata {
                    name: "c.txt".into(),
                    size: 1,
                    blake3_hash: None,
                },
            ],
        ];

        for bad_files in bad_offers {
            let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);
            let ep_b_task = Arc::clone(&ep_b);
            let accept_task = tokio::spawn(async move {
                let conn_b = ep_b_task
                    .accept_connection()
                    .await
                    .expect("accept")
                    .expect("conn");
                let res = receiver
                    .receive_one(&conn_b, peer_a_id, |_| true, None, cancel_channel().1)
                    .await;
                let _ = conn_b.closed().await;
                res
            });

            let conn_a = ep_a
                .connect(&id_b.device_id(), &b_addrs)
                .await
                .expect("connect");
            let (mut send, mut recv) = conn_a.open_bi().await.expect("open bi");
            let transfer_id = TransferId::generate().expect("tid");
            write_control_message(
                &mut send,
                &ControlMessage::TransferOffer {
                    transfer_id,
                    files: bad_files,
                },
                limits.max_control_message_bytes,
            )
            .await
            .expect("write bad offer");

            match read_control_message(&mut recv, limits.max_control_message_bytes)
                .await
                .expect("read response")
            {
                Some(ControlMessage::OfferResponse { accept: false, .. }) => {}
                other => panic!("expected OfferResponse(accept: false), got {other:?}"),
            }
            conn_a.close(0u32.into(), b"done");

            let recv_err = accept_task.await.expect("join").expect_err("must reject");
            assert!(matches!(
                recv_err,
                TransferError::InvalidFilename(_) | TransferError::TooManyFiles { .. }
            ));
        }

        // Oversized length prefix must fail immediately without huge allocation.
        let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);
        let ep_b_task = Arc::clone(&ep_b);
        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b_task
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let res = receiver
                .receive_one(&conn_b, peer_a_id, |_| true, None, cancel_channel().1)
                .await;
            let _ = conn_b.closed().await;
            res
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");
        let (mut send, mut recv) = conn_a.open_bi().await.expect("open bi");
        send.write_all(&u32::MAX.to_be_bytes())
            .await
            .expect("write huge header");
        send.finish().expect("finish");
        // Wait for receiver to abort/finish control stream (or EOF), then close connection.
        let _ = recv.read_to_end(1024).await;
        conn_a.close(0u32.into(), b"done");
        let err = accept_task
            .await
            .expect("join")
            .expect_err("must reject huge frame");
        assert!(matches!(err, TransferError::FrameTooLarge { .. }));

        assert!(!dst_dir.exists());
        ep_a.close().await;
        ep_b.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiver_rejection_and_concurrency_limit_work() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_path = dir.path().join("note.txt");
        let dst_dir = dir.path().join("dst");
        fs::write(&src_path, b"do not accept").expect("write");

        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let peer_a_id = id_a.device_id();
        let ep_b = Arc::new(ep_b);
        let b_addrs = ep_b.bound_sockets();

        // 1. User rejects offer.
        let receiver = TransferReceiver::new(
            &dst_dir,
            ProtocolLimits::default(),
            FileCollisionPolicy::Rename,
        );
        let ep_b_task = Arc::clone(&ep_b);
        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b_task
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let res = receiver
                .receive_one(&conn_b, peer_a_id, |_| false, None, cancel_channel().1)
                .await;
            let _ = conn_b.closed().await;
            res
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");
        let err = send_files(
            &conn_a,
            std::slice::from_ref(&src_path),
            ProtocolLimits::default(),
            None,
            cancel_channel().1,
        )
        .await
        .expect_err("must be rejected");
        assert!(matches!(err, TransferError::Rejected { .. }));
        conn_a.close(0u32.into(), b"done");
        assert!(matches!(
            accept_task.await.expect("join"),
            Err(TransferError::Rejected { .. })
        ));

        // 2. Concurrency limit = 0 rejects immediately.
        let zero_limits = ProtocolLimits {
            max_concurrent_transfers: 0,
            ..ProtocolLimits::default()
        };
        let receiver_full =
            TransferReceiver::new(&dst_dir, zero_limits, FileCollisionPolicy::Rename);
        let ep_b_task = Arc::clone(&ep_b);
        let accept_task = tokio::spawn(async move {
            let conn_b = ep_b_task
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let res = receiver_full
                .receive_one(&conn_b, peer_a_id, |_| true, None, cancel_channel().1)
                .await;
            let _ = conn_b.closed().await;
            res
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");
        let err = send_files(
            &conn_a,
            &[src_path],
            ProtocolLimits::default(),
            None,
            cancel_channel().1,
        )
        .await
        .expect_err("must fail concurrency limit");
        assert!(matches!(err, TransferError::Rejected { .. }));
        conn_a.close(0u32.into(), b"done");
        assert!(matches!(
            accept_task.await.expect("join"),
            Err(TransferError::TooManyConcurrentTransfers { max: 0 })
        ));

        ep_a.close().await;
        ep_b.close().await;
    })
    .await
    .expect("test timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receive_from_offer_async_accepts_and_rejects_via_oneshot() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_path = dir.path().join("async.txt");
        let dst_dir = dir.path().join("dst");
        fs::write(&src_path, b"async offer payload").expect("write src");

        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits::default();
        let receiver = Arc::new(TransferReceiver::new(
            &dst_dir,
            limits,
            FileCollisionPolicy::Rename,
        ));

        let (accept_tx, accept_rx) = tokio::sync::oneshot::channel::<bool>();
        let (reject_tx, reject_rx) = tokio::sync::oneshot::channel::<bool>();

        let peer_a_id = id_a.device_id();
        let recv_task = tokio::spawn({
            let receiver = Arc::clone(&receiver);
            async move {
                let conn_b = ep_b
                    .accept_connection()
                    .await
                    .expect("accept")
                    .expect("conn");

                // First offer: accepted via oneshot
                let (ctrl_send, mut ctrl_recv) = conn_b.accept_bi().await.expect("bi 1");
                let Some(ControlMessage::TransferOffer { transfer_id, files }) =
                    read_control_message(&mut ctrl_recv, limits.max_control_message_bytes)
                        .await
                        .expect("read 1")
                else {
                    panic!("expected first offer");
                };
                let ok_summary = receiver
                    .receive_from_offer_async(
                        &conn_b,
                        ctrl_send,
                        ctrl_recv,
                        peer_a_id,
                        transfer_id,
                        files,
                        |_| async move { accept_rx.await.unwrap_or(false) },
                        None,
                        cancel_channel().1,
                    )
                    .await
                    .expect("first transfer accepted");
                assert_eq!(ok_summary.files.len(), 1);

                // Second offer: rejected via oneshot
                let (ctrl_send, mut ctrl_recv) = conn_b.accept_bi().await.expect("bi 2");
                let Some(ControlMessage::TransferOffer { transfer_id, files }) =
                    read_control_message(&mut ctrl_recv, limits.max_control_message_bytes)
                        .await
                        .expect("read 2")
                else {
                    panic!("expected second offer");
                };
                let rej_res = receiver
                    .receive_from_offer_async(
                        &conn_b,
                        ctrl_send,
                        ctrl_recv,
                        peer_a_id,
                        transfer_id,
                        files,
                        |_| async move { reject_rx.await.unwrap_or(false) },
                        None,
                        cancel_channel().1,
                    )
                    .await;
                assert!(matches!(rej_res, Err(TransferError::Rejected { .. })));

                let _ = conn_b.closed().await;
                ep_b.close().await;
            }
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");

        let _ = accept_tx.send(true);
        let sent = send_files(
            &conn_a,
            std::slice::from_ref(&src_path),
            limits,
            None,
            cancel_channel().1,
        )
        .await
        .expect("send accepted");
        assert_eq!(sent.files_sent, 1);

        let _ = reject_tx.send(false);
        let err = send_files(&conn_a, &[src_path], limits, None, cancel_channel().1)
            .await
            .expect_err("send rejected");
        assert!(matches!(err, TransferError::Rejected { .. }));

        conn_a.close(0u32.into(), b"done");
        recv_task.await.expect("join recv");
        ep_a.close().await;
        assert_eq!(
            fs::read(dst_dir.join("async.txt")).expect("read received"),
            b"async offer payload"
        );
    })
    .await
    .expect("test timed out");
}

struct MemStreamSource {
    name: String,
    data: Vec<u8>,
    pos: std::sync::Mutex<usize>,
}

impl quicshare_core::StreamFileSource for MemStreamSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    fn read_chunk(&self, max_bytes: usize) -> std::io::Result<Vec<u8>> {
        let mut pos = self.pos.lock().expect("lock");
        if *pos >= self.data.len() {
            return Ok(Vec::new());
        }
        let end = (*pos + max_bytes).min(self.data.len());
        let out = self.data[*pos..end].to_vec();
        *pos = end;
        Ok(out)
    }

    fn reset(&self) -> std::io::Result<()> {
        *self.pos.lock().expect("lock") = 0;
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_stream_sources_transfers_and_verifies_blake3() {
    tokio::time::timeout(TEST_TIMEOUT, async {
        let dir = tempfile::tempdir().expect("tempdir");
        let dst_dir = dir.path().join("dst");
        let payload: Vec<u8> = (0..(1024 * 600)).map(|i| (i % 251) as u8).collect();
        let expected_hash = *blake3::hash(&payload).as_bytes();

        let (id_a, id_b, ep_a, ep_b) = setup_paired_endpoints().await;
        let b_addrs = ep_b.bound_sockets();
        let limits = ProtocolLimits::default();
        let receiver = TransferReceiver::new(&dst_dir, limits, FileCollisionPolicy::Rename);
        let peer_a = id_a.device_id();

        let recv_task = tokio::spawn(async move {
            let conn = ep_b
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let summary = receiver
                .receive_one(&conn, peer_a, |_| true, None, cancel_channel().1)
                .await
                .expect("receive");
            let _ = conn.closed().await;
            ep_b.close().await;
            summary
        });

        let conn_a = ep_a
            .connect(&id_b.device_id(), &b_addrs)
            .await
            .expect("connect");
        let source: Arc<dyn quicshare_core::StreamFileSource> = Arc::new(MemStreamSource {
            name: "streamed.bin".into(),
            data: payload.clone(),
            pos: std::sync::Mutex::new(0),
        });
        let sent = quicshare_core::send_stream_sources(
            &conn_a,
            vec![source],
            limits,
            None,
            cancel_channel().1,
        )
        .await
        .expect("send stream");
        assert_eq!(sent.files_sent, 1);
        assert_eq!(sent.total_bytes_sent, payload.len() as u64);
        conn_a.close(0u32.into(), b"done");

        let recv = recv_task.await.expect("join");
        ep_a.close().await;
        assert_eq!(recv.files[0].blake3_hash, expected_hash);
        assert_eq!(
            fs::read(dst_dir.join("streamed.bin")).expect("read"),
            payload
        );
    })
    .await
    .expect("test timed out");
}
