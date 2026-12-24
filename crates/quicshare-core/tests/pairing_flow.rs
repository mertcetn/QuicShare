use std::time::{Duration, Instant};

use quicshare_core::{
    DeviceIdentity, FilePairedDeviceStore, MemoryPairedDeviceStore, PairedDeviceStore, PairingCode,
    PairingConfig, PairingError, PairingJoiner, PairingOffer, pair_in_process, pair_in_process_at,
};

fn wrong_code_different_from(correct: &PairingCode) -> PairingCode {
    let raw = correct.display_code().replace('-', "");
    let numeric: u32 = raw.parse().expect("numeric pairing code");
    let wrong_num = (numeric + 1) % 1_000_000;
    PairingCode::parse(&format!("{wrong_num:06}")).expect("parse wrong code")
}

#[test]
fn in_process_pairing_succeeds_and_persists_both_stores() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_a_path = dir.path().join("a").join("devices.cbor");
    let store_b_path = dir.path().join("b").join("devices.cbor");

    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = FilePairedDeviceStore::new(&store_a_path);
    let store_b = FilePairedDeviceStore::new(&store_b_path);

    let mut offer = PairingOffer::new("Alice Laptop", PairingConfig::default()).expect("offer");
    let shown_code = offer.display_code().expect("display code");
    let entered_code = PairingCode::parse(&shown_code).expect("parse shown code");

    let (b_seen_by_a, a_seen_by_b) = pair_in_process(
        &mut offer,
        &id_a,
        &store_a,
        entered_code,
        "Bob Phone",
        &id_b,
        &store_b,
    )
    .expect("pairing should succeed");

    assert_eq!(b_seen_by_a.device_id, id_b.device_id());
    assert_eq!(b_seen_by_a.device_name, "Bob Phone");
    assert_eq!(a_seen_by_b.device_id, id_a.device_id());
    assert_eq!(a_seen_by_b.device_name, "Alice Laptop");

    // Reload both stores from disk to verify persistence of pinned public keys.
    let reloaded_a = FilePairedDeviceStore::new(&store_a_path);
    let reloaded_b = FilePairedDeviceStore::new(&store_b_path);

    let entry_b = reloaded_a
        .get(&id_b.device_id())
        .expect("get b")
        .expect("b stored on a");
    let entry_a = reloaded_b
        .get(&id_a.device_id())
        .expect("get a")
        .expect("a stored on b");
    assert_eq!(entry_b.device_name, "Bob Phone");
    assert_eq!(entry_a.device_name, "Alice Laptop");
}

#[test]
fn wrong_code_fails_without_leaking_right_code_or_polluting_stores() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = MemoryPairedDeviceStore::new();
    let store_b = MemoryPairedDeviceStore::new();

    let mut offer = PairingOffer::new("Desktop", PairingConfig::default()).expect("offer");
    let correct_grouped = offer.display_code().expect("code");
    let correct_digits = correct_grouped.replace('-', "");
    let correct_code = PairingCode::parse(&correct_grouped).expect("parse correct");
    let wrong_code = wrong_code_different_from(&correct_code);

    let err = pair_in_process(
        &mut offer, &id_a, &store_a, wrong_code, "Tablet", &id_b, &store_b,
    )
    .expect_err("wrong code must fail");

    assert!(matches!(err, PairingError::AuthenticationFailed));
    let err_display = err.to_string();
    let err_debug = format!("{err:?}");
    let offer_debug = format!("{offer:?}");
    for text in [&err_display, &err_debug, &offer_debug] {
        assert!(!text.contains(&correct_grouped));
        assert!(!text.contains(&correct_digits));
    }

    assert!(store_a.list().expect("list a").is_empty());
    assert!(store_b.list().expect("list b").is_empty());
}

#[test]
fn attempt_limit_locks_out_even_correct_code_after_max_attempts() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = MemoryPairedDeviceStore::new();
    let store_b = MemoryPairedDeviceStore::new();

    let config = PairingConfig::default();
    let mut offer = PairingOffer::new("Alice", config).expect("offer");
    let correct = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
    let wrong = wrong_code_different_from(&correct);

    for i in 0..config.max_attempts {
        let err = pair_in_process(
            &mut offer,
            &id_a,
            &store_a,
            wrong.clone(),
            "Mallory",
            &id_b,
            &store_b,
        )
        .expect_err("wrong attempt must fail");
        assert!(matches!(err, PairingError::AuthenticationFailed));
        assert_eq!(offer.attempts_used(), i + 1);
    }

    assert_eq!(offer.attempts_remaining(), 0);
    assert!(matches!(
        offer.display_code(),
        Err(PairingError::TooManyAttempts { max_attempts: 5 })
    ));

    let err = pair_in_process(&mut offer, &id_a, &store_a, correct, "Bob", &id_b, &store_b)
        .expect_err("6th attempt must be locked out");
    assert!(matches!(
        err,
        PairingError::TooManyAttempts { max_attempts: 5 }
    ));
    assert!(store_a.list().expect("list a").is_empty());
    assert!(store_b.list().expect("list b").is_empty());
}

#[test]
fn correct_code_succeeds_after_earlier_failed_attempts_and_is_single_use() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = MemoryPairedDeviceStore::new();
    let store_b = MemoryPairedDeviceStore::new();

    let mut offer = PairingOffer::new("Alice", PairingConfig::default()).expect("offer");
    let correct = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");
    let wrong = wrong_code_different_from(&correct);

    for _ in 0..2 {
        assert!(matches!(
            pair_in_process(
                &mut offer,
                &id_a,
                &store_a,
                wrong.clone(),
                "Bob",
                &id_b,
                &store_b,
            ),
            Err(PairingError::AuthenticationFailed)
        ));
    }

    pair_in_process(
        &mut offer,
        &id_a,
        &store_a,
        correct.clone(),
        "Bob",
        &id_b,
        &store_b,
    )
    .expect("retry before lockout should succeed");
    assert!(offer.is_used());

    let reuse_err = pair_in_process(&mut offer, &id_a, &store_a, correct, "Bob", &id_b, &store_b)
        .expect_err("code must be single-use");
    assert!(matches!(reuse_err, PairingError::CodeAlreadyUsed));
}

#[test]
fn expired_pairing_code_is_rejected() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = MemoryPairedDeviceStore::new();
    let store_b = MemoryPairedDeviceStore::new();

    let config = PairingConfig::default();
    let t0 = Instant::now();
    let mut offer = PairingOffer::new_at("Alice", config, t0).expect("offer");
    let code = PairingCode::parse(&offer.display_code_at(t0).expect("code")).expect("parse");

    let expired_at = t0 + config.code_ttl;
    assert!(offer.is_expired_at(expired_at));

    let err = pair_in_process_at(
        &mut offer, &id_a, &store_a, code, "Bob", &id_b, &store_b, expired_at,
    )
    .expect_err("expired code must fail");
    assert!(matches!(err, PairingError::CodeExpired));
}

#[test]
fn tampered_wire_message_and_self_pairing_are_rejected() {
    let id_a = DeviceIdentity::generate().expect("id a");
    let id_b = DeviceIdentity::generate().expect("id b");
    let store_a = MemoryPairedDeviceStore::new();
    let store_b = MemoryPairedDeviceStore::new();

    let config = PairingConfig::default();
    let mut offer = PairingOffer::new("Alice", config).expect("offer");
    let code = PairingCode::parse(&offer.display_code().expect("code")).expect("parse");

    // Self-pairing with identical identity must be rejected.
    let err = pair_in_process(
        &mut offer,
        &id_a,
        &store_a,
        code.clone(),
        "Alice Self",
        &id_a,
        &store_b,
    )
    .expect_err("self-pairing must fail");
    assert!(matches!(err, PairingError::SelfPairing));

    // Tampered ResponderFinish ciphertext must fail authentication.
    let (pending_a, hello_wire) = offer.begin_attempt().expect("begin");
    let (_pending_b, mut responder_wire) =
        PairingJoiner::start(code, "Bob", config, &id_b, &hello_wire).expect("joiner start");
    let last = responder_wire.len() - 1;
    responder_wire[last] ^= 0x01;

    let err = offer
        .complete_attempt(pending_a, &responder_wire, &id_a, &store_a)
        .expect_err("tampered message must fail");
    assert!(matches!(err, PairingError::AuthenticationFailed));
    assert!(store_a.list().expect("list a").is_empty());

    // Sanity check: custom short TTL also works cleanly.
    let short_cfg = PairingConfig {
        code_ttl: Duration::from_secs(5),
        max_attempts: 2,
        max_message_bytes: 4096,
    };
    let t0 = Instant::now();
    let mut short_offer = PairingOffer::new_at("Short", short_cfg, t0).expect("short offer");
    assert!(!short_offer.is_expired_at(t0 + Duration::from_secs(4)));
    assert!(short_offer.is_expired_at(t0 + Duration::from_secs(5)));
    assert!(
        short_offer
            .begin_attempt_at(t0 + Duration::from_secs(5))
            .is_err()
    );
}
