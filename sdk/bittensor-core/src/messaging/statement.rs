//! Statement signing, verification, and public/moderation/DM builders on top of `subtensor-statement`.

use crate::messaging::{
    crypto::{dm_topic, verify_signature, WalletKey},
    AccountId, Channel, Error, Hash, ModAction, Scope, SpaceId, Statement, StatementBody,
};
use codec::Encode;
use core::ops::Deref;
use rand_core::{CryptoRng, RngCore};

/// A canonical [`Statement`] whose signature has been verified against `genesis` and `stmt.signer`
/// (or freshly signed by [`sign_statement`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedStatement(Statement);

impl VerifiedStatement {
    pub fn statement(&self) -> &Statement {
        &self.0
    }

    pub fn into_inner(self) -> Statement {
        self.0
    }

    pub fn hash(&self) -> Hash {
        self.0.hash()
    }

    pub fn encode(&self) -> Vec<u8> {
        self.0.encode()
    }
}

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
///
/// Callers checking statements from untrusted nodes must also verify on-chain authorization
/// (`stmt.body.author == stmt.signer` or `messaging_can_sign(author, signer)`).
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

pub fn open_public_message(
    expected_space: &SpaceId,
    expected_channel: u16,
    stmt: &VerifiedStatement,
) -> Result<Vec<u8>, Error> {
    if stmt.body.scope
        != (Scope::Public {
            space: *expected_space,
            channel_id: expected_channel,
        })
        || stmt.body.channel.is_some()
    {
        return Err(Error::InvalidPayload("not a matching public message"));
    }
    Ok(stmt.body.data.clone())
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
        action.encode_payload(),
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

// --- Universal zero-setup direct messages ---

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

/// Builds a zero-setup DM encrypted directly to `recipient` (`sr25519` or `ed25519`) and posted
/// to `dm_topic(g, recipient)`.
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

/// Opens a DM statement encrypted for `wallet` (when `outgoing_recipient` is `None`) or sent by
/// `wallet` to `outgoing_recipient` (`Some(target_key)`).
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
    let target = match outgoing_recipient {
        Some(r) => *r,
        None => wallet.public(),
    };
    if topic != dm_topic(&g, &target) {
        return Err(Error::InvalidPayload("DM topic mismatch"));
    }
    let aad = dm_aad(&g, &stmt.body.author, &stmt.signer, &target, &topic);
    wallet.open_dm(&aad, &stmt.body.data, outgoing_recipient)
}
