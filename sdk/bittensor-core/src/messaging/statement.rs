//! Statement signing, verification, and public/moderation/DM/group builders on `subtensor-statement`.

use crate::messaging::{
    crypto::{dm_topic, group_topic, open_group, seal_group, verify_signature, WalletKey},
    AccountId, Channel, Error, ModAction, Scope, SpaceId, Statement, StatementBody,
};
use codec::Encode;
use core::ops::Deref;
use rand_core::{CryptoRng, RngCore};

/// A canonical [`Statement`] verified against `genesis` and `stmt.signer` (or freshly signed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedStatement(Statement);

impl Deref for VerifiedStatement {
    type Target = Statement;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Builds and signs a canonical statement under `wallet`, enforcing wire size and scope rules.
pub fn sign_statement(
    wallet: &WalletKey,
    author: AccountId,
    scope: Scope,
    channel: Option<Channel>,
    time: u64,
    data: Vec<u8>,
) -> Result<VerifiedStatement, Error> {
    let body = StatementBody {
        author,
        scope,
        channel,
        time,
        data,
    };
    let signing_msg = Statement::signing_message(&wallet.genesis(), &body);
    let stmt = Statement {
        body,
        signer: wallet.public(),
        signature: wallet.sign(&signing_msg),
    };
    let encoded = stmt.encode();
    let max = stmt.max_size();
    if encoded.len() > max {
        return Err(Error::Oversized {
            len: encoded.len(),
            max,
        });
    }
    Statement::decode_canonical(&encoded).map_err(Error::InvalidPayload)?;
    Ok(VerifiedStatement(stmt))
}

/// Decodes a canonical statement and verifies its signature under `stmt.signer`.
pub fn decode_and_verify(genesis: &[u8; 32], raw: &[u8]) -> Result<VerifiedStatement, Error> {
    let stmt = Statement::decode_canonical(raw).map_err(Error::InvalidPayload)?;
    let signing_msg = Statement::signing_message(genesis, &stmt.body);
    if !verify_signature(&stmt.signer, &signing_msg, &stmt.signature) {
        return Err(Error::InvalidSignature);
    }
    Ok(VerifiedStatement(stmt))
}

// --- Public channels & moderation ---

pub fn build_public_message(
    wallet: &WalletKey,
    author: AccountId,
    space: SpaceId,
    channel_id: u16,
    time_ms: u64,
    data: Vec<u8>,
) -> Result<VerifiedStatement, Error> {
    sign_statement(
        wallet,
        author,
        Scope::Public { space, channel_id },
        None,
        time_ms,
        data,
    )
}

pub fn build_public_mod_action(
    wallet: &WalletKey,
    moderator: AccountId,
    space: SpaceId,
    time_ms: u64,
    action: &ModAction,
) -> Result<VerifiedStatement, Error> {
    sign_statement(
        wallet,
        moderator,
        Scope::Moderation { space },
        Some(action.expected_channel()),
        time_ms,
        action.encode(),
    )
}

pub fn open_public_mod_action(
    expected_space: &SpaceId,
    stmt: &VerifiedStatement,
) -> Result<ModAction, Error> {
    if stmt.body.scope
        != (Scope::Moderation {
            space: *expected_space,
        })
    {
        return Err(Error::InvalidPayload("not a matching moderation action"));
    }
    let action = ModAction::decode_canonical(&stmt.body.data)
        .ok_or(Error::InvalidPayload("malformed moderation action"))?;
    if stmt.body.channel != Some(action.expected_channel()) {
        return Err(Error::InvalidPayload("moderation channel mismatch"));
    }
    Ok(action)
}

// --- Universal direct messages ---

fn dm_aad(
    genesis: &[u8; 32],
    author: &AccountId,
    signer: &[u8; 32],
    recipient: &AccountId,
    topic: &[u8; 32],
) -> Vec<u8> {
    [
        b"samp/dm".as_slice(),
        genesis,
        author,
        signer,
        recipient,
        topic,
    ]
    .concat()
}

pub fn build_dm_message<R: RngCore + CryptoRng>(
    wallet: &WalletKey,
    author: AccountId,
    recipient: AccountId,
    time_ms: u64,
    plaintext: &[u8],
    rng: &mut R,
) -> Result<VerifiedStatement, Error> {
    let g = wallet.genesis();
    let topic = dm_topic(&g, &recipient);
    let aad = dm_aad(&g, &author, &wallet.public(), &recipient, &topic);
    let data = wallet.seal_dm(&recipient, &aad, plaintext, rng)?;
    sign_statement(
        wallet,
        author,
        Scope::Private { topic },
        None,
        time_ms,
        data,
    )
}

pub fn open_dm_message(
    wallet: &WalletKey,
    outgoing_recipient: Option<&AccountId>,
    stmt: &VerifiedStatement,
) -> Result<Vec<u8>, Error> {
    let g = wallet.genesis();
    let Scope::Private { topic } = stmt.body.scope else {
        return Err(Error::InvalidPayload("not a private DM statement"));
    };
    if stmt.body.channel.is_some() {
        return Err(Error::InvalidPayload(
            "DM message must not set channel slot",
        ));
    }
    let target = outgoing_recipient
        .copied()
        .unwrap_or_else(|| wallet.public());
    if topic != dm_topic(&g, &target) {
        return Err(Error::InvalidPayload("DM topic mismatch"));
    }
    let aad = dm_aad(&g, &stmt.body.author, &stmt.signer, &target, &topic);
    wallet.open_dm(&aad, &stmt.body.data, outgoing_recipient)
}

// --- Symmetric-key private groups ---

fn group_aad(
    genesis: &[u8; 32],
    author: &AccountId,
    signer: &[u8; 32],
    topic: &[u8; 32],
) -> Vec<u8> {
    [b"samp/group".as_slice(), genesis, author, signer, topic].concat()
}

pub fn build_group_message<R: RngCore + CryptoRng>(
    wallet: &WalletKey,
    author: AccountId,
    group_key: &[u8; 32],
    time_ms: u64,
    plaintext: &[u8],
    rng: &mut R,
) -> Result<VerifiedStatement, Error> {
    let g = wallet.genesis();
    let topic = group_topic(&g, group_key);
    let aad = group_aad(&g, &author, &wallet.public(), &topic);
    let data = seal_group(&g, group_key, &aad, plaintext, rng)?;
    sign_statement(
        wallet,
        author,
        Scope::Private { topic },
        None,
        time_ms,
        data,
    )
}

pub fn open_group_message(
    genesis: &[u8; 32],
    group_key: &[u8; 32],
    stmt: &VerifiedStatement,
) -> Result<Vec<u8>, Error> {
    let Scope::Private { topic } = stmt.body.scope else {
        return Err(Error::InvalidPayload("not a private group statement"));
    };
    if stmt.body.channel.is_some() {
        return Err(Error::InvalidPayload(
            "group message must not set channel slot",
        ));
    }
    if topic != group_topic(genesis, group_key) {
        return Err(Error::InvalidPayload("group topic mismatch"));
    }
    let aad = group_aad(genesis, &stmt.body.author, &stmt.signer, &topic);
    open_group(genesis, group_key, &aad, &stmt.body.data)
}

// --- Replaceable slot records (profiles, space pins, encrypted self-sync) ---

/// Deterministic 32-byte replaceable slot ID from a UTF-8 slot name.
pub fn slot_id(name: &str) -> Channel {
    subtensor_statement::blake2_256(&[b"samp/slot", name.as_bytes()])
}

/// Public-readable profile / agent-card topic for `account`.
pub fn profile_topic(genesis: &[u8; 32], account: &AccountId) -> subtensor_statement::Topic {
    subtensor_statement::blake2_256(&[b"samp/profile", genesis, account])
}

/// Encrypted self-sync topic keyed to `encryption_key` (separate from DM inbox).
pub fn self_record_topic(
    genesis: &[u8; 32],
    encryption_key: &AccountId,
) -> subtensor_statement::Topic {
    subtensor_statement::blake2_256(&[b"samp/self", genesis, encryption_key])
}

/// Public-space metadata / pinned announcement topic.
pub fn space_meta_topic(genesis: &[u8; 32], space: &SpaceId) -> subtensor_statement::Topic {
    subtensor_statement::blake2_256(&[b"samp/space-meta", genesis, space])
}

fn self_record_aad(
    genesis: &[u8; 32],
    author: &AccountId,
    signer: &[u8; 32],
    topic: &[u8; 32],
    slot: &Channel,
) -> Vec<u8> {
    [
        b"samp/self-rec".as_slice(),
        genesis,
        author,
        signer,
        topic,
        slot,
    ]
    .concat()
}

/// Builds a replaceable record encrypted to `wallet`'s own key under `self_record_topic`.
pub fn build_self_record<R: RngCore + CryptoRng>(
    wallet: &WalletKey,
    author: AccountId,
    slot: Channel,
    time_ms: u64,
    plaintext: &[u8],
    rng: &mut R,
) -> Result<VerifiedStatement, Error> {
    let g = wallet.genesis();
    let owner = wallet.public();
    let topic = self_record_topic(&g, &owner);
    let aad = self_record_aad(&g, &author, &owner, &topic, &slot);
    let data = wallet.seal_dm(&owner, &aad, plaintext, rng)?;
    sign_statement(
        wallet,
        author,
        Scope::Private { topic },
        Some(slot),
        time_ms,
        data,
    )
}

/// Decrypts a replaceable self-record created by [`build_self_record`].
pub fn open_self_record(
    wallet: &WalletKey,
    expected_slot: Option<&Channel>,
    stmt: &VerifiedStatement,
) -> Result<Vec<u8>, Error> {
    let g = wallet.genesis();
    let Scope::Private { topic } = stmt.body.scope else {
        return Err(Error::InvalidPayload("not a private self-record statement"));
    };
    let Some(slot) = stmt.body.channel else {
        return Err(Error::InvalidPayload("self-record must set channel slot"));
    };
    if let Some(exp) = expected_slot {
        if &slot != exp {
            return Err(Error::InvalidPayload("self-record slot mismatch"));
        }
    }
    let owner = wallet.public();
    if stmt.signer != owner {
        return Err(Error::InvalidPayload("self-record signer mismatch"));
    }
    if topic != self_record_topic(&g, &owner) {
        return Err(Error::InvalidPayload("self-record topic mismatch"));
    }
    let aad = self_record_aad(&g, &stmt.body.author, &stmt.signer, &topic, &slot);
    wallet.open_dm(&aad, &stmt.body.data, None)
}
