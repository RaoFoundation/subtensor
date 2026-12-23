#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

use bittensor_core::keys::{Keypair, CRYPTO_ED25519, CRYPTO_SR25519};
use bittensor_core::messaging::{
    build_dm_message, build_group_message, build_public_message, build_public_mod_action,
    build_self_record, decode_and_verify, open_dm_message, open_group_message,
    open_public_mod_action, open_self_record, self_record_topic, sign_statement, slot_id,
    ModAction, Scope, WalletKey,
};
use codec::Encode;
use rand_core::OsRng;

fn kp(seed: u8, crypto: u8) -> Keypair {
    Keypair::from_seed(&[seed; 32], crypto).unwrap()
}

#[test]
fn public_messages_and_moderation_roundtrip() {
    let g = [0xAA; 32];
    let space = [0xBB; 32];
    let wallet = WalletKey::from_keypair(g, &kp(1, CRYPTO_SR25519)).unwrap();

    let stmt = build_public_message(
        &wallet,
        wallet.public(),
        space,
        0,
        1_700_000_000_000,
        b"hi".to_vec(),
    )
    .unwrap();
    let decoded = decode_and_verify(&g, &stmt.encode()).unwrap();
    assert_eq!(decoded.body.data, b"hi");

    let ban = ModAction::Ban {
        account: [0x99; 32],
        active: true,
    };
    let mod_stmt =
        build_public_mod_action(&wallet, wallet.public(), space, 1_700_000_001_000, &ban).unwrap();
    let mod_dec = decode_and_verify(&g, &mod_stmt.encode()).unwrap();
    assert_eq!(open_public_mod_action(&space, &mod_dec).unwrap(), ban);
}

#[test]
fn dm_universal_sr25519_ed25519_matrix_and_private_groups() {
    let g = [0x33; 32];
    let sr_a = WalletKey::from_keypair(g, &kp(10, CRYPTO_SR25519)).unwrap();
    let sr_b = WalletKey::from_keypair(g, &kp(11, CRYPTO_SR25519)).unwrap();
    let ed_a = WalletKey::from_keypair(g, &kp(12, CRYPTO_ED25519)).unwrap();
    let ed_b = WalletKey::from_keypair(g, &kp(13, CRYPTO_ED25519)).unwrap();
    let outsider = WalletKey::from_keypair(g, &kp(14, CRYPTO_SR25519)).unwrap();

    for (sender, recip) in [
        (&sr_a, &sr_b),
        (&sr_a, &ed_b),
        (&ed_a, &sr_b),
        (&ed_a, &ed_b),
    ] {
        let stmt = build_dm_message(
            sender,
            sender.public(),
            recip.public(),
            1_700_000_000_000,
            b"secret dm",
            &mut OsRng,
        )
        .unwrap();
        let verified = decode_and_verify(&g, &stmt.encode()).unwrap();
        assert_eq!(
            open_dm_message(recip, None, &verified).unwrap(),
            b"secret dm"
        );
        assert_eq!(
            open_dm_message(sender, Some(&recip.public()), &verified).unwrap(),
            b"secret dm"
        );
        assert!(open_dm_message(&outsider, None, &verified).is_err());
    }

    // Symmetric-key private group: members with key decrypt, wrong key fails.
    let group_key = [0x77; 32];
    let wrong_key = [0x88; 32];
    let gstmt = build_group_message(
        &ed_a,
        ed_a.public(),
        &group_key,
        1_700_000_002_000,
        b"group hello",
        &mut OsRng,
    )
    .unwrap();
    let gver = decode_and_verify(&g, &gstmt.encode()).unwrap();
    assert_eq!(
        open_group_message(&g, &group_key, &gver).unwrap(),
        b"group hello"
    );
    assert!(open_group_message(&g, &wrong_key, &gver).is_err());

    // Encrypted replaceable self-record: owner decrypts, outsider and wrong-slot fail.
    let slot = slot_id("groups");
    let rec = build_self_record(
        &sr_a,
        sr_a.public(),
        slot,
        1_700_000_003_000,
        b"{\"ops\":\"0x77\"}",
        &mut OsRng,
    )
    .unwrap();
    let rec_ver = decode_and_verify(&g, &rec.encode()).unwrap();
    assert_eq!(
        open_self_record(&sr_a, Some(&slot), &rec_ver).unwrap(),
        b"{\"ops\":\"0x77\"}"
    );
    assert!(open_self_record(&sr_a, Some(&slot_id("other")), &rec_ver).is_err());
    assert!(open_self_record(&outsider, Some(&slot), &rec_ver).is_err());

    // An attacker sealing a statement to `sr_a`'s self-record topic cannot pass `open_self_record`.
    let target_topic = self_record_topic(&g, &sr_a.public());
    let injected_aad = [
        b"samp/self-rec".as_slice(),
        &g,
        &outsider.public(),
        &outsider.public(),
        &target_topic,
        &slot,
    ]
    .concat();
    let injected_data = outsider
        .seal_dm(&sr_a.public(), &injected_aad, b"attacker", &mut OsRng)
        .unwrap();
    let injected = sign_statement(
        &outsider,
        outsider.public(),
        Scope::Private {
            topic: target_topic,
        },
        Some(slot),
        1_700_000_003_001,
        injected_data,
    )
    .unwrap();
    let injected_ver = decode_and_verify(&g, &injected.encode()).unwrap();
    assert!(open_self_record(&sr_a, Some(&slot), &injected_ver).is_err());
}
