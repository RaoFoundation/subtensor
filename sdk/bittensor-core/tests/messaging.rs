#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use bittensor_core::keys::{Keypair, CRYPTO_ED25519, CRYPTO_SR25519};
use bittensor_core::messaging::{
    build_dm_message, build_public_message, build_public_mod_action, decode_and_verify,
    dispatch_json, dm_topic, open_dm_message, open_public_message, open_public_mod_action,
    space_id, ModAction, WalletKey,
};
use rand_core::OsRng;

#[test]
fn sr25519_and_ed25519_direct_and_proxy_public_messages() {
    let genesis = [0x11; 32];
    let space = space_id(&genesis, Some((7, 1)));
    let alice = WalletKey::from_sr25519_seed(genesis, [0x01; 32]).unwrap();
    let proxy = WalletKey::from_sr25519_seed(genesis, [0x02; 32]).unwrap();
    let ed = WalletKey::from_ed25519_seed(genesis, [0x03; 32]);

    // Direct sr25519 public message.
    let s1 =
        build_public_message(&alice, alice.public(), space, 0, 1_000, b"hello".to_vec()).unwrap();
    let v1 = decode_and_verify(&genesis, &s1.encode()).unwrap();
    assert_eq!(v1.body.author, alice.public());
    assert_eq!(v1.signer, alice.public());
    assert_eq!(open_public_message(&space, 0, &v1).unwrap(), b"hello");

    // Proxy-signed public message (`author = alice`, `signer = proxy`).
    let s2 =
        build_public_message(&proxy, alice.public(), space, 0, 1_001, b"proxied".to_vec()).unwrap();
    let v2 = decode_and_verify(&genesis, &s2.encode()).unwrap();
    assert_eq!(v2.body.author, alice.public());
    assert_eq!(v2.signer, proxy.public());
    assert_eq!(open_public_message(&space, 0, &v2).unwrap(), b"proxied");

    // Direct ed25519 public message.
    let s3 = build_public_message(&ed, ed.public(), space, 0, 1_002, b"ed-hello".to_vec()).unwrap();
    let v3 = decode_and_verify(&genesis, &s3.encode()).unwrap();
    assert_eq!(v3.body.author, ed.public());
    assert_eq!(open_public_message(&space, 0, &v3).unwrap(), b"ed-hello");

    // Remove and Ban moderation actions (canonical SCALE, no Pin).
    for act in [
        ModAction::Remove { target: v1.hash() },
        ModAction::Ban {
            account: ed.public(),
            active: true,
        },
    ] {
        let m = build_public_mod_action(&proxy, alice.public(), space, 1_003, &act).unwrap();
        let vm = decode_and_verify(&genesis, &m.encode()).unwrap();
        assert_eq!(open_public_mod_action(&space, &vm).unwrap(), act);
    }
}

#[test]
fn universal_zero_setup_dms_across_all_sr25519_and_ed25519_pairs() {
    let genesis = [0x22; 32];
    let sr_a = WalletKey::from_sr25519_seed(genesis, [0x11; 32]).unwrap();
    let sr_b = WalletKey::from_sr25519_seed(genesis, [0x22; 32]).unwrap();
    let ed_a = WalletKey::from_ed25519_seed(genesis, [0x33; 32]);
    let ed_b = WalletKey::from_ed25519_seed(genesis, [0x44; 32]);
    let outsider_sr = WalletKey::from_sr25519_seed(genesis, [0x55; 32]).unwrap();
    let outsider_ed = WalletKey::from_ed25519_seed(genesis, [0x66; 32]);

    let pairs: [(&str, &WalletKey, &WalletKey); 4] = [
        ("sr->sr", &sr_a, &sr_b),
        ("sr->ed", &sr_a, &ed_b),
        ("ed->sr", &ed_a, &sr_b),
        ("ed->ed", &ed_a, &ed_b),
    ];

    for (label, sender, recipient) in pairs {
        let payload = format!("zero-setup {label}").into_bytes();
        let sent = build_dm_message(
            sender,
            sender.public(),
            recipient.public(),
            2_000,
            &payload,
            &mut OsRng,
        )
        .unwrap();
        let verified = decode_and_verify(&genesis, &sent.encode()).unwrap();

        // Recipient opens without knowing sender's scheme or doing any setup.
        assert_eq!(
            open_dm_message(recipient, None, &verified).unwrap(),
            payload,
            "recipient failed for {label}"
        );
        // Sender re-opens its own outgoing DM deterministically.
        assert_eq!(
            open_dm_message(sender, Some(&recipient.public()), &verified).unwrap(),
            payload,
            "sender self-decrypt failed for {label}"
        );
        // Outsiders cannot decrypt.
        assert!(open_dm_message(&outsider_sr, None, &verified).is_err());
        assert!(open_dm_message(&outsider_ed, None, &verified).is_err());
    }

    // Per-recipient DM topics are distinct per recipient key.
    assert_ne!(
        dm_topic(&genesis, &sr_b.public()),
        dm_topic(&genesis, &ed_b.public())
    );

    // Bridge JSON roundtrip passing Keypair handles directly (sr25519 -> ed25519).
    let sr_kp = Keypair::from_seed(&[0x11; 32], CRYPTO_SR25519).unwrap();
    let ed_kp = Keypair::from_seed(&[0x44; 32], CRYPTO_ED25519).unwrap();
    let dm_json: serde_json::Value = serde_json::from_str(&dispatch_json(
        "dm.build_message",
        &serde_json::json!({
            "genesis": format!("0x{}", hex::encode(genesis)),
            "recipient": format!("0x{}", hex::encode(ed_kp.public_key_bytes())),
            "timeMs": 2_010,
            "data": format!("0x{}", hex::encode(b"via-bridge")),
        })
        .to_string(),
        Some(&sr_kp),
    ))
    .unwrap();
    let raw_hex = dm_json["value"]["raw"].as_str().unwrap();
    let opened_json: serde_json::Value = serde_json::from_str(&dispatch_json(
        "dm.open_message",
        &serde_json::json!({
            "genesis": format!("0x{}", hex::encode(genesis)),
            "raw": raw_hex,
        })
        .to_string(),
        Some(&ed_kp),
    ))
    .unwrap();
    assert_eq!(
        opened_json["value"]["data"],
        format!("0x{}", hex::encode(b"via-bridge"))
    );
}
