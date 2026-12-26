use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use iroh_relay::server::{RelayConfig, Server as RelayServer, ServerConfig as RelayServerConfig};
use quicshare_core::{
    DeviceIdentity, FileCollisionPolicy, MemoryPairedDeviceStore, PairingCode, PairingConfig,
    PairingOffer, ProtocolLimits, QuicShareEndpoint, TransferReceiver, TransportConfig, VaultKey,
    body_blake3_hex, bytes_to_hex, cancel_channel, decrypt_blob_stream, encrypt_blob_stream,
    encrypt_metadata, hash_file_streaming, pair_in_process, send_files, sign_enrollment_token,
    sign_server_request,
};
use quicshare_server::AppState;
use quicshare_server::auth::now_unix;
use quicshare_server::config::ServerConfig;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn spawn_test_server(
    max_storage_bytes: u64,
) -> (
    String,
    AppState,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let dir = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");

    let cfg = ServerConfig {
        bind_addr: addr,
        data_dir: dir.path().to_path_buf(),
        rp_id: "localhost".into(),
        rp_origin: format!("http://localhost:{}", addr.port()),
        max_storage_bytes,
        max_blob_bytes: max_storage_bytes,
        max_chunk_bytes: 128 * 1024,
        auth_rate_limit_per_minute: 200,
        rate_limit_per_minute: 500,
        ..ServerConfig::default()
    };

    let state = AppState::from_config(cfg).expect("state");
    let router = state.router();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (base_url, state, dir, handle)
}

fn test_client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn setup_and_login(client: &Client, base: &str, e2e_enabled: bool) -> String {
    let mut payload = json!({
        "username": "owner",
        "password": "correct-horse-battery-staple",
        "e2e_enabled": e2e_enabled,
    });
    if e2e_enabled {
        payload["wrapped_vault_key"] = json!("opaque-client-wrapped-key");
        payload["kdf_params"] = json!("pbkdf2-sha256-600000");
    }
    let resp = client
        .post(format!("{base}/api/v1/setup"))
        .json(&payload)
        .send()
        .await
        .expect("setup");
    let status = resp.status();
    let text = resp.text().await.expect("text");
    assert_eq!(status, StatusCode::OK, "setup body: {text}");
    let body: Value = serde_json::from_str(&text).expect("json");
    body["token"].as_str().expect("token").to_owned()
}

async fn enroll_device(
    client: &Client,
    base: &str,
    owner_token: &str,
    identity: &DeviceIdentity,
    name: &str,
) {
    let tok_resp = client
        .post(format!("{base}/api/v1/devices/enroll-token"))
        .bearer_auth(owner_token)
        .send()
        .await
        .expect("enroll token");
    assert_eq!(tok_resp.status(), StatusCode::OK);
    let tok_body: Value = tok_resp.json().await.expect("json");
    let enroll_token = tok_body["token"].as_str().expect("token");

    let sig = bytes_to_hex(&sign_enrollment_token(identity, enroll_token));
    let reg = client
        .post(format!("{base}/api/v1/devices/register"))
        .json(&json!({
            "enrollment_token": enroll_token,
            "device_id": identity.device_id().to_hex(),
            "device_name": name,
            "signature": sig,
        }))
        .send()
        .await
        .expect("register");
    assert_eq!(reg.status(), StatusCode::CREATED);
}

fn signed_headers(
    identity: &DeviceIdentity,
    method: &str,
    path_and_query: &str,
    body: &[u8],
) -> reqwest::header::HeaderMap {
    let digest = *blake3::hash(body).as_bytes();
    let signed =
        sign_server_request(identity, method, path_and_query, now_unix(), &digest).expect("sign");
    let mut map = reqwest::header::HeaderMap::new();
    map.insert("x-quicshare-device", signed.device_id.parse().expect("hdr"));
    map.insert(
        "x-quicshare-timestamp",
        signed.timestamp.to_string().parse().expect("hdr"),
    );
    map.insert("x-quicshare-nonce", signed.nonce.parse().expect("hdr"));
    map.insert(
        "x-quicshare-signature",
        signed.signature.parse().expect("hdr"),
    );
    map
}

#[tokio::test]
async fn setup_login_enrollment_and_signed_device_auth() {
    let (base, _state, _dir, handle) = spawn_test_server(10 * 1024 * 1024).await;
    let client = test_client();

    let status_resp = client
        .get(format!("{base}/api/v1/auth/status"))
        .send()
        .await
        .expect("status");
    let status_code = status_resp.status();
    let status_text = status_resp.text().await.expect("text");
    assert_eq!(status_code, StatusCode::OK, "status body: {status_text}");
    let status: Value = serde_json::from_str(&status_text).expect("json");
    assert_eq!(status["initialized"], false);

    let owner_token = setup_and_login(&client, &base, true).await;

    // Second setup must be rejected with 409 Conflict.
    let dup = client
        .post(format!("{base}/api/v1/setup"))
        .json(&json!({
            "username": "attacker",
            "password": "another-long-password",
            "e2e_enabled": false,
        }))
        .send()
        .await
        .expect("dup setup");
    assert_eq!(dup.status(), StatusCode::CONFLICT);

    // Wrong password rejected.
    let bad_login = client
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json!({
            "username": "owner",
            "password": "wrong-password-1234",
        }))
        .send()
        .await
        .expect("bad login");
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);

    // Valid password succeeds.
    let good_login = client
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json!({
            "username": "owner",
            "password": "correct-horse-battery-staple",
        }))
        .send()
        .await
        .expect("good login");
    assert_eq!(good_login.status(), StatusCode::OK);

    // Enroll device and verify signed request + replay rejection + unregistered rejection.
    let alice = DeviceIdentity::generate().expect("alice");
    let mallory = DeviceIdentity::generate().expect("mallory");
    enroll_device(&client, &base, &owner_token, &alice, "Alice Laptop").await;

    let valid_hdrs = signed_headers(&alice, "GET", "/api/v1/blobs", &[]);
    let ok = client
        .get(format!("{base}/api/v1/blobs"))
        .headers(valid_hdrs.clone())
        .send()
        .await
        .expect("list");
    assert_eq!(ok.status(), StatusCode::OK);

    // Replaying exact same nonce must fail.
    let replay = client
        .get(format!("{base}/api/v1/blobs"))
        .headers(valid_hdrs)
        .send()
        .await
        .expect("replay");
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);

    // Unregistered device must fail.
    let mallory_hdrs = signed_headers(&mallory, "GET", "/api/v1/blobs", &[]);
    let unreg = client
        .get(format!("{base}/api/v1/blobs"))
        .headers(mallory_hdrs)
        .send()
        .await
        .expect("unreg");
    assert_eq!(unreg.status(), StatusCode::UNAUTHORIZED);

    handle.abort();
}

#[tokio::test]
async fn resumable_e2e_blob_transfer_unreadable_on_disk_range_quota_and_expiry() {
    let (base, state, _dir, handle) = spawn_test_server(4096).await;
    let client = test_client();
    let owner_token = setup_and_login(&client, &base, true).await;

    let alice = DeviceIdentity::generate().expect("alice");
    let bob = DeviceIdentity::generate().expect("bob");
    enroll_device(&client, &base, &owner_token, &alice, "Alice").await;
    enroll_device(&client, &base, &owner_token, &bob, "Bob").await;

    let vault_key = VaultKey::generate().expect("vault key");
    let plaintext = b"TOP-SECRET-QUICSHARE-PAYLOAD-DO-NOT-LEAK-ON-SERVER-DISK-".repeat(25);
    let mut ciphertext = Vec::new();
    encrypt_blob_stream(&vault_key, &plaintext[..], &mut ciphertext, 256).expect("encrypt");
    let enc_meta = bytes_to_hex(
        &encrypt_metadata(&vault_key, br#"{"name":"secret.txt","mime":"text/plain"}"#)
            .expect("meta"),
    );
    let ct_hash = body_blake3_hex(&ciphertext);

    // Single-blob size limit rejection check (8192 > max_blob_bytes=4096).
    let over_body = serde_json::to_vec(&json!({
        "total_size": 8192,
        "encrypted": true,
        "encrypted_meta": enc_meta,
    }))
    .expect("json");
    let over = client
        .post(format!("{base}/api/v1/blobs/uploads"))
        .headers(signed_headers(
            &alice,
            "POST",
            "/api/v1/blobs/uploads",
            &over_body,
        ))
        .header("content-type", "application/json")
        .body(over_body)
        .send()
        .await
        .expect("over max blob");
    assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Init upload.
    let init_body = serde_json::to_vec(&json!({
        "total_size": ciphertext.len(),
        "encrypted": true,
        "encrypted_meta": enc_meta,
        "expected_blake3": ct_hash,
        "ttl_secs": 120,
    }))
    .expect("json");
    let init_resp = client
        .post(format!("{base}/api/v1/blobs/uploads"))
        .headers(signed_headers(
            &alice,
            "POST",
            "/api/v1/blobs/uploads",
            &init_body,
        ))
        .header("content-type", "application/json")
        .body(init_body)
        .send()
        .await
        .expect("init");
    assert_eq!(init_resp.status(), StatusCode::CREATED);
    let init_json: Value = init_resp.json().await.expect("json");
    let upload_id = init_json["upload_id"].as_str().expect("upload_id");
    let upload_path = format!("/api/v1/blobs/uploads/{upload_id}");

    // Split upload into two resumable chunks.
    let split = ciphertext.len() / 2;
    let c1 = &ciphertext[..split];
    let c2 = &ciphertext[split..];

    let p1 = client
        .patch(format!("{base}{upload_path}"))
        .headers(signed_headers(&alice, "PATCH", &upload_path, c1))
        .header("upload-offset", "0")
        .body(c1.to_vec())
        .send()
        .await
        .expect("patch 1");
    assert_eq!(p1.status(), StatusCode::NO_CONTENT);

    // Check server offset via HEAD (simulating reconnect/resume).
    let head = client
        .head(format!("{base}{upload_path}"))
        .headers(signed_headers(&alice, "HEAD", &upload_path, &[]))
        .send()
        .await
        .expect("head");
    assert_eq!(head.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        head.headers()
            .get("upload-offset")
            .and_then(|v| v.to_str().ok()),
        Some(split.to_string().as_str())
    );

    let p2 = client
        .patch(format!("{base}{upload_path}"))
        .headers(signed_headers(&alice, "PATCH", &upload_path, c2))
        .header("upload-offset", split.to_string())
        .body(c2.to_vec())
        .send()
        .await
        .expect("patch 2");
    assert_eq!(p2.status(), StatusCode::NO_CONTENT);

    let complete_path = format!("{upload_path}/complete");
    let comp = client
        .post(format!("{base}{complete_path}"))
        .headers(signed_headers(&alice, "POST", &complete_path, &[]))
        .send()
        .await
        .expect("complete");
    assert_eq!(comp.status(), StatusCode::CREATED);
    let blob_json: Value = comp.json().await.expect("json");
    let blob_id = blob_json["blob_id"].as_str().expect("blob_id");

    // Total storage quota rejection check (used ~1521 + 3000 > 4096).
    let quota_body = serde_json::to_vec(&json!({
        "total_size": 3000,
        "encrypted": true,
        "encrypted_meta": enc_meta,
    }))
    .expect("json");
    let quota_resp = client
        .post(format!("{base}/api/v1/blobs/uploads"))
        .headers(signed_headers(
            &alice,
            "POST",
            "/api/v1/blobs/uploads",
            &quota_body,
        ))
        .header("content-type", "application/json")
        .body(quota_body)
        .send()
        .await
        .expect("over quota");
    assert_eq!(quota_resp.status(), StatusCode::INSUFFICIENT_STORAGE);

    // Raw blob on disk MUST NOT contain plaintext.
    let disk_path = state.storage.blob_path(blob_id).expect("disk path");
    let disk_bytes = std::fs::read(&disk_path).expect("read disk blob");
    assert!(
        !disk_bytes.windows(16).any(|w| w == b"TOP-SECRET-QUICS"),
        "stored blob must be unreadable ciphertext"
    );

    // Bob downloads with HTTP Range (first 16 bytes + remainder) and decrypts.
    let dl_path = format!("/api/v1/blobs/{blob_id}");
    let r1 = client
        .get(format!("{base}{dl_path}"))
        .headers(signed_headers(&bob, "GET", &dl_path, &[]))
        .header("range", "bytes=0-15")
        .send()
        .await
        .expect("range 1");
    assert_eq!(r1.status(), StatusCode::PARTIAL_CONTENT);
    let part1 = r1.bytes().await.expect("bytes");
    assert_eq!(part1.len(), 16);

    let full = client
        .get(format!("{base}{dl_path}"))
        .headers(signed_headers(&bob, "GET", &dl_path, &[]))
        .send()
        .await
        .expect("full");
    assert_eq!(full.status(), StatusCode::OK);
    let full_bytes = full.bytes().await.expect("bytes");
    let mut decrypted = Vec::new();
    decrypt_blob_stream(&vault_key, &full_bytes[..], &mut decrypted).expect("decrypt");
    assert_eq!(decrypted, plaintext);

    // Expiry sweeper removes expired blob from DB and disk.
    let (u_exp, b_exp) = state.run_sweep(now_unix() + 3600).expect("sweep");
    assert_eq!(u_exp, 0);
    assert_eq!(b_exp, 1);
    assert!(!disk_path.exists());

    handle.abort();
}

#[tokio::test]
async fn optional_unencrypted_mode_can_upgrade_to_e2e_later() {
    let (base, _state, _dir, handle) = spawn_test_server(1024 * 1024).await;
    let client = test_client();
    let owner_token = setup_and_login(&client, &base, false).await;

    let init = client
        .post(format!("{base}/api/v1/blobs/uploads"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "total_size": 5,
            "encrypted": false,
            "plain_name": "note.txt",
            "plain_mime": "text/plain",
        }))
        .send()
        .await
        .expect("init plain");
    assert_eq!(init.status(), StatusCode::CREATED);
    let uid = init.json::<Value>().await.expect("json")["upload_id"]
        .as_str()
        .expect("uid")
        .to_owned();

    let p = client
        .patch(format!("{base}/api/v1/blobs/uploads/{uid}"))
        .bearer_auth(&owner_token)
        .header("upload-offset", "0")
        .body("hello")
        .send()
        .await
        .expect("patch");
    assert_eq!(p.status(), StatusCode::NO_CONTENT);

    let comp = client
        .post(format!("{base}/api/v1/blobs/uploads/{uid}/complete"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .expect("complete");
    assert_eq!(comp.status(), StatusCode::CREATED);

    // Upgrade to E2E later.
    let upgrade = client
        .put(format!("{base}/api/v1/vault/enable-e2e"))
        .bearer_auth(&owner_token)
        .json(&json!({
            "wrapped_vault_key": "new-wrapped-key",
            "kdf_params": "pbkdf2-sha256-600000",
        }))
        .send()
        .await
        .expect("upgrade");
    assert_eq!(upgrade.status(), StatusCode::NO_CONTENT);

    let vault: Value = client
        .get(format!("{base}/api/v1/vault"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .expect("vault")
        .json()
        .await
        .expect("json");
    assert_eq!(vault["e2e_enabled"], true);
    assert_eq!(vault["wrapped_vault_key"], "new-wrapped-key");

    // Prior unencrypted blob remains readable.
    let list: Vec<Value> = client
        .get(format!("{base}/api/v1/blobs"))
        .bearer_auth(&owner_token)
        .send()
        .await
        .expect("list")
        .json()
        .await
        .expect("json");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["encrypted"], false);

    handle.abort();
}

#[tokio::test]
async fn passkey_endpoints_enforce_auth_and_return_webauthn_challenges() {
    let (base, _state, _dir, handle) = spawn_test_server(1024 * 1024).await;
    let client = test_client();
    let owner_token = setup_and_login(&client, &base, true).await;

    // Unauthenticated registration start must fail.
    let unauth = client
        .post(format!("{base}/api/v1/auth/passkey/register/start"))
        .json(&json!({ "label": "My Bitwarden" }))
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authenticated registration start returns valid WebAuthn CreationChallengeResponse.
    let reg_start = client
        .post(format!("{base}/api/v1/auth/passkey/register/start"))
        .bearer_auth(&owner_token)
        .json(&json!({ "label": "My Bitwarden", "prf_salt": "salt-b64" }))
        .send()
        .await
        .expect("reg start");
    assert_eq!(reg_start.status(), StatusCode::OK);
    let body: Value = reg_start.json().await.expect("json");
    assert!(body["challenge_id"].as_str().is_some());
    assert!(body["options"]["publicKey"]["challenge"].as_str().is_some());

    // Login start before any passkey is registered returns 404.
    let login_none = client
        .post(format!("{base}/api/v1/auth/passkey/login/start"))
        .send()
        .await
        .expect("login start none");
    assert_eq!(login_none.status(), StatusCode::NOT_FOUND);

    handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn udp_blocked_peers_transfer_file_via_self_hosted_iroh_relay() {
    tokio::time::timeout(Duration::from_secs(30), async {
        // Spawn an HTTP/WebSocket-only local iroh-relay server (no UDP/QUIC address discovery).
        let mut relay_cfg = RelayServerConfig::default();
        relay_cfg.relay = Some(RelayConfig::new(SocketAddr::from(([127, 0, 0, 1], 0))));
        let relay = RelayServer::spawn(relay_cfg).await.expect("spawn relay");
        let relay_addr = relay.http_addr().expect("relay http addr");
        let relay_url = format!("http://{relay_addr}");

        let id_a = DeviceIdentity::generate().expect("id a");
        let id_b = DeviceIdentity::generate().expect("id b");
        let store_a = Arc::new(MemoryPairedDeviceStore::new());
        let store_b = Arc::new(MemoryPairedDeviceStore::new());
        let mut offer = PairingOffer::new("Alice", PairingConfig::default()).expect("offer");
        let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
        pair_in_process(&mut offer, &id_a, &*store_a, code, "Bob", &id_b, &*store_b).expect("pair");

        let cfg = TransportConfig {
            bind_addr_v4: Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
            bind_addr_v6: None,
            relay_url: Some(relay_url.clone()),
        };
        let ep_a = QuicShareEndpoint::bind(&id_a, store_a, cfg.clone())
            .await
            .expect("bind a");
        let ep_b = QuicShareEndpoint::bind(&id_b, store_b, cfg)
            .await
            .expect("bind b");

        ep_a.online().await;
        ep_b.online().await;

        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("relayed.bin");
        let dst = dir.path().join("dst");
        let payload = vec![0x5Au8; 512 * 1024];
        std::fs::write(&src, &payload).expect("write src");
        let (_, expected_hash) = hash_file_streaming(&src).await.expect("hash");

        let receiver =
            TransferReceiver::new(&dst, ProtocolLimits::default(), FileCollisionPolicy::Rename);
        let peer_a_id = id_a.device_id();
        let recv_task = tokio::spawn(async move {
            let conn = ep_b
                .accept_connection()
                .await
                .expect("accept")
                .expect("conn");
            let summary = receiver
                .receive_one(&conn, peer_a_id, |_| true, None, cancel_channel().1)
                .await
                .expect("receive");
            let _ = conn.closed().await;
            ep_b.close().await;
            summary
        });

        // Connect using ONLY the relay URL (zero direct IP addresses).
        let conn_a = ep_a
            .connect_with_relay(&id_b.device_id(), &[], Some(&relay_url))
            .await
            .expect("connect via relay");
        let sent = send_files(
            &conn_a,
            &[src],
            ProtocolLimits::default(),
            None,
            cancel_channel().1,
        )
        .await
        .expect("send via relay");
        assert_eq!(sent.files_sent, 1);
        conn_a.close(0u32.into(), b"done");

        let summary = recv_task.await.expect("join recv");
        assert_eq!(summary.files[0].blake3_hash, expected_hash);
        ep_a.close().await;
        let _ = relay.shutdown().await;
    })
    .await
    .expect("relay test timed out");
}
