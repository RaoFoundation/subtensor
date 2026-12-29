//! How messages go between the hub and the portals, with no contract on Bittensor.
//!
//! ## The bridge validators
//!
//! The admin registers the bridge validators by the Ethereum addresses of their bridge
//! keys ([`Pallet::add_bridge_authority`]), and sets how many of them must agree: the
//! threshold, from one to their number. A bridge key is a secp256k1 key of its own, apart
//! from the keys that author and finalize Bittensor's blocks. Each change of the set or of
//! the threshold is a new epoch, and goes to every portal in a message
//! ([`Message::ValidatorSet`]) that the set before the change signs.
//!
//! ## From a portal to the hub
//!
//! A portal emits each order with its body. Each bridge validator's node watches the
//! portal, and when enough blocks confirm an order ([`crate::Confirmations`]) it sends the hub a
//! free attestation of it: an unsigned transaction that its bridge key signs
//! ([`Attestation::Order`]). When the threshold of validators attested the same body for
//! the bridge's next order, the hub settles it. No relayer and no storage off the chain
//! takes part.
//!
//! ## From the hub to a portal
//!
//! The hub queues each message for a portal in Hyperlane's format: version 3, the
//! bridge's nonce, the hub's domain, the hub as sender, the portal's domain and the portal
//! as recipient, and the ABI body ([`crate::wire`]). Each message is a leaf of the hub's
//! merkle tree, which the hub keeps as Hyperlane's `MerkleTreeHook` does. When the block
//! that queued a message is final, each bridge validator of the message's epoch signs its
//! checkpoint (the hub's domain, the tree, the root and index after the leaf, and the
//! message's id) as a Hyperlane validator does, and sends the signature to the hub
//! ([`Attestation::Signature`]). The hub keeps the signatures with the message.
//!
//! Anyone can then relay it: read the message and its signatures from the hub and call
//! `process` on the destination's Mailbox, which asks the portal's security module (a
//! multisig module of Hyperlane's kind whose set the hub's messages change). The Mailbox
//! takes each message once. The hub drops a message only when the threshold of
//! validators attests that it was delivered, once the destination confirms it
//! ([`Attestation::Delivered`]).
//!
//! ## The attestations
//!
//! An attestation is an unsigned transaction: no fee, no account. The hub admits one only
//! with a valid signature of a registered bridge key, at most one of each validator for
//! each message and kind, and only for a message that exists and still waits for it. At
//! most [`crate::Config::MaxAttestationsPerBlock`] go in a block.

use alloc::vec::Vec;
use codec::{Decode, Encode};
use frame_support::{ensure, pallet_prelude::*, storage::with_storage_layer};
use scale_info::TypeInfo;
use sp_core::{H160, H256};
use sp_io::hashing::keccak_256;
use sp_runtime::{
    DispatchError, DispatchResult,
    traits::AccountIdConversion,
    transaction_validity::{InvalidTransaction, TransactionValidityError},
};
use subtensor_runtime_common::rails::{BridgeId, OriginChain, RailsStaking};

use crate::{
    Attestation, AttestationPolicy, AttestationPolicyOf, AttestationProof, Authorities,
    AuthorityEpoch, AuthoritySet, AuthoritySets, BridgeAuthorities, BridgeThreshold, Config,
    Deliveries, Error, Event, MAX_AUTHORITIES, MAX_BASKET_VALIDATORS, MLDSA65_SIGNATURE_LEN,
    MerkleTree, Message, NextOrder, Order, OrderBodies, OrderLimit, OrderVoters, OrderVotes,
    Outbound, Outbox, Outcome, Pallet, Paused, Pending, PendingSetChanges, PqKey, PqKeys,
    ReadyOrders, RetiredEpochs, Signatures, WeightInfo, baskets, transport, wire,
};

/// The key type of the bridge keys in a node's keystore.
pub const BRIDGE_KEY_TYPE: sp_core::crypto::KeyTypeId = sp_core::crypto::KeyTypeId(*b"brdg");

/// The depth of the merkle tree, as Hyperlane's.
pub const TREE_DEPTH: usize = 32;

/// The version of Hyperlane's message format.
pub const HYPERLANE_VERSION: u8 = 3;

/// What an attestation's signature is over, before the hub's domain and the attestation.
pub const ATTESTATION_TAG: &[u8] = b"bittensor-rails/attestation/v1";

/// The roots of empty trees of each height.
pub fn zero_hashes() -> [H256; TREE_DEPTH] {
    let mut zeros = [H256::zero(); TREE_DEPTH];
    let mut current = H256::zero();
    for zero in zeros.iter_mut() {
        *zero = current;
        current = hash_pair(&current, &current);
    }
    zeros
}

fn hash_pair(left: &H256, right: &H256) -> H256 {
    let mut both = [0u8; 64];
    both[..32].copy_from_slice(left.as_bytes());
    both[32..].copy_from_slice(right.as_bytes());
    H256(keccak_256(&both))
}

impl MerkleTree {
    /// Adds `leaf`. Fails when the tree is full.
    #[allow(clippy::result_unit_err)]
    pub fn insert(&mut self, leaf: H256) -> Result<(), ()> {
        let count = self.count.checked_add(1).ok_or(())?;
        self.count = count;
        let mut size = count;
        let mut node = leaf;
        for branch in self.branch.iter_mut() {
            if size & 1 == 1 {
                *branch = node;
                return Ok(());
            }
            node = hash_pair(branch, &node);
            size /= 2;
        }
        Err(())
    }

    /// The root of the tree as it is.
    pub fn root(&self) -> H256 {
        let zeros = zero_hashes();
        let mut current = H256::zero();
        for (height, (branch, zero)) in self.branch.iter().zip(zeros.iter()).enumerate() {
            current = if (self.count >> height) & 1 == 1 {
                hash_pair(branch, &current)
            } else {
                hash_pair(&current, zero)
            };
        }
        current
    }
}

/// The bytes of a message in Hyperlane's format.
pub fn hyperlane_message(
    nonce: u32,
    origin: u32,
    sender: H256,
    destination: u32,
    recipient: H256,
    body: &[u8],
) -> Vec<u8> {
    let mut message = Vec::with_capacity(77usize.saturating_add(body.len()));
    message.push(HYPERLANE_VERSION);
    message.extend_from_slice(&nonce.to_be_bytes());
    message.extend_from_slice(&origin.to_be_bytes());
    message.extend_from_slice(sender.as_bytes());
    message.extend_from_slice(&destination.to_be_bytes());
    message.extend_from_slice(recipient.as_bytes());
    message.extend_from_slice(body);
    message
}

/// A hash as Ethereum's `personal_sign` signs it.
pub fn eth_signed(hash: &[u8; 32]) -> [u8; 32] {
    let mut prefixed = Vec::with_capacity(60);
    prefixed.extend_from_slice(b"\x19Ethereum Signed Message:\n32");
    prefixed.extend_from_slice(hash);
    keccak_256(&prefixed)
}

/// What a Hyperlane validator signs for a checkpoint: Hyperlane's `CheckpointLib.digest`.
pub fn checkpoint_digest(origin: u32, hook: H256, root: H256, index: u32, id: H256) -> [u8; 32] {
    let mut domain = Vec::with_capacity(45);
    domain.extend_from_slice(&origin.to_be_bytes());
    domain.extend_from_slice(hook.as_bytes());
    domain.extend_from_slice(b"HYPERLANE");
    let domain_hash = keccak_256(&domain);
    let mut checkpoint = Vec::with_capacity(100);
    checkpoint.extend_from_slice(&domain_hash);
    checkpoint.extend_from_slice(root.as_bytes());
    checkpoint.extend_from_slice(&index.to_be_bytes());
    checkpoint.extend_from_slice(id.as_bytes());
    eth_signed(&keccak_256(&checkpoint))
}

/// What a bridge key signs for an attestation to the hub of `domain` on the chain whose
/// genesis block is `genesis`. The genesis hash keeps a test network's attestations off
/// the main network even when both have the same domain and the same validator keys.
pub fn attestation_digest(domain: u32, genesis: H256, attestation: &Attestation) -> [u8; 32] {
    eth_signed(&keccak_256(&attestation_payload(
        domain,
        genesis,
        attestation,
    )))
}

fn attestation_payload(domain: u32, genesis: H256, attestation: &Attestation) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(ATTESTATION_TAG);
    payload.extend_from_slice(&domain.to_be_bytes());
    payload.extend_from_slice(genesis.as_bytes());
    attestation.encode_to(&mut payload);
    payload
}

/// The context of the ML-DSA-65 signatures of attestations (FIPS 204 `ctx`).
pub const PQ_ATTESTATION_CONTEXT: &[u8] = b"bittensor/rails/attest/v1";

/// What it costs at most to verify one ML-DSA-65 signature, besides the attestation.
pub const PQ_VERIFY_WEIGHT: Weight = Weight::from_parts(500_000_000, 0);

/// What a post-quantum key signs for an attestation to the hub of `domain`: the whole
/// payload, not a hash of it. A keccak digest has the collision resistance of 128 bits
/// against a classical computer, less against a quantum one; the payload is short.
pub fn pq_attestation_message(domain: u32, genesis: H256, attestation: &Attestation) -> Vec<u8> {
    attestation_payload(domain, genesis, attestation)
}

/// Whether `signature` is the ML-DSA-65 signature of `message` by `key`.
pub fn verify_pq(key: &PqKey, message: &[u8], signature: &[u8]) -> bool {
    let Ok(signature) = <&[u8; MLDSA65_SIGNATURE_LEN]>::try_from(signature) else {
        return false;
    };
    subtensor_hashed::mldsa::verify_message(key, message, PQ_ATTESTATION_CONTEXT, signature)
}

/// Half the order of secp256k1, big-endian: the largest `s` of a canonical signature.
const SECP256K1_HALF_N: [u8; 32] = [
    0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0x5d, 0x57, 0x6e, 0x73, 0x57, 0xa4, 0x50, 0x1d, 0xdf, 0xe9, 0x2f, 0x46, 0x68, 0x1b, 0x20, 0xa0,
];

/// The Ethereum address of the key that signed `digest`, from a signature in the one form
/// that every verifier takes: `v` of 27 or 28, and `s` above zero and at most half the
/// curve's order. OpenZeppelin's `ECDSA.recover`, which the security module of each portal
/// runs, refuses `v` of 0 or 1 and a high `s`. A signature the hub kept in another form
/// would hold a message at the portal for good: the hub stops taking signatures at the
/// threshold, so no better one could take its place.
pub fn recover(signature: &[u8; 65], digest: &[u8; 32]) -> Option<H160> {
    let s: [u8; 32] = signature.get(32..64)?.try_into().ok()?;
    if s == [0u8; 32] || s > SECP256K1_HALF_N {
        return None;
    }
    let mut normalized = *signature;
    let v = normalized.get_mut(64)?;
    *v = match *v {
        27 => 0,
        28 => 1,
        _ => return None,
    };
    let public = sp_io::crypto::secp256k1_ecdsa_recover(&normalized, digest).ok()?;
    Some(address_of_uncompressed(&public))
}

/// The Ethereum address of an uncompressed public key without its prefix byte.
pub fn address_of_uncompressed(public: &[u8; 64]) -> H160 {
    let hash = keccak_256(public);
    H160::from_slice(hash.get(12..).unwrap_or(&[0u8; 20]))
}

/// The Ethereum address of a compressed public key, as a node's keystore keeps it.
pub fn address_of_compressed(public: &[u8; 33]) -> Option<H160> {
    let key = libsecp256k1::PublicKey::parse_compressed(public).ok()?;
    let full = key.serialize();
    let tail: [u8; 64] = full.get(1..)?.try_into().ok()?;
    Some(address_of_uncompressed(&tail))
}

impl<T: Config> Pallet<T> {
    /// The sender of the hub's messages, as a portal knows it (`gateway`): the hub's
    /// account.
    pub fn hub_sender() -> H256 {
        account_word(&Self::hub_account())
    }

    /// The account that stands for the hub's merkle tree in a checkpoint, where
    /// Hyperlane names its `MerkleTreeHook`. Nobody holds a key to it.
    pub fn hook_account() -> T::AccountId {
        <T as Config>::PalletId::get().into_sub_account_truncating(*b"hok/")
    }

    /// The tree's identifier in a checkpoint. It names the hub's genesis block, so that the
    /// checkpoints of a test network or a clone of the hub name another tree: a portal's
    /// `RailsIsm` takes the checkpoints of its own hub's tree only, even where the same
    /// validator keys sign for both.
    pub fn hook_id() -> H256 {
        let mut named = Self::genesis_hash().as_bytes().to_vec();
        named.extend_from_slice(account_word(&Self::hook_account()).as_bytes());
        H256(sp_io::hashing::keccak_256(&named))
    }

    /// The weight that an attestation declares: one that completes an order, which the
    /// hub then settles.
    pub fn attest_weight() -> Weight {
        <T as Config>::WeightInfo::attest().saturating_add(Self::settle_weight())
    }

    /// At least the weight of settling one order: the heaviest route.
    pub fn settle_weight() -> Weight {
        let weights = [
            <T as Config>::WeightInfo::execute(),
            <T as Config>::WeightInfo::execute_stable_for_alpha(),
            <T as Config>::WeightInfo::execute_stable_for_credits(),
            <T as Config>::WeightInfo::execute_alpha_for_alpha(),
            <T as Config>::WeightInfo::execute_alpha_for_stable(),
            <T as Config>::WeightInfo::execute_alpha_for_credits(),
            <T as Config>::WeightInfo::execute_alpha_for_alpha_refunded(),
            <T as Config>::WeightInfo::execute_stable_for_basket(),
            <T as Config>::WeightInfo::execute_basket_for_stable(),
        ];
        let heaviest = weights
            .into_iter()
            .fold(Weight::zero(), |heaviest, weight| heaviest.max(weight));
        // What the unstakes of a sale of a basket read of the lists of hotkeys, at their
        // longest: the most that a sale reads.
        heaviest
            .saturating_add(T::Staking::unstake_walk_bound().saturating_mul(
                u64::from(MAX_BASKET_VALIDATORS).saturating_mul(baskets::WALKS_PER_ROOT_UNSTAKE),
            ))
            // The beta allowlist: its switch and the payer.
            .saturating_add(T::DbWeight::get().reads(2))
    }

    /// The nonce from which the hub takes no attestation of an order of `bridge` yet:
    /// past the order limit by the places of the queue, as far as a portal that ran past
    /// its limit could have gone. Bounds what a validator can make the hub store.
    pub fn attestable_below(bridge: BridgeId) -> u64 {
        OrderLimit::<T>::get(bridge)
            .max(NextOrder::<T>::get(bridge))
            .saturating_add(u64::from(T::MaxOutbox::get()))
    }

    /// The set of bridge validators of `epoch`.
    pub fn authority_set(epoch: u32) -> AuthoritySet {
        AuthoritySets::<T>::get(epoch).unwrap_or_default()
    }

    /// The epoch whose set signs a message of `epoch` to the portal of `bridge`: its own,
    /// or the heir's once `retire_epochs` retired it. The portal's `RailsIsm` decides the
    /// same way.
    pub fn signing_epoch(bridge: BridgeId, epoch: u32) -> u32 {
        match RetiredEpochs::<T>::get(bridge) {
            Some((below, heir)) if epoch < below => heir,
            _ => epoch,
        }
    }

    /// The set that signs a message of `epoch` to the portal of `bridge`.
    pub fn signing_set(bridge: BridgeId, epoch: u32) -> AuthoritySet {
        Self::authority_set(Self::signing_epoch(bridge, epoch))
    }

    /// The hash of the hub's genesis block, which every attestation names.
    pub fn genesis_hash() -> H256 {
        let hash = frame_system::Pallet::<T>::block_hash(
            frame_system::pallet_prelude::BlockNumberFor::<T>::default(),
        );
        H256::from_slice(hash.as_ref())
    }

    /// The bridge validator whose `proof` of `attestation` the policy takes, if one is.
    pub fn prover(attestation: &Attestation, proof: &AttestationProof) -> Option<H160> {
        let domain = T::HubDomain::get();
        let genesis = Self::genesis_hash();
        let policy = AttestationPolicyOf::<T>::get();
        let pq_signed = |validator: H160, signature: &[u8]| {
            PqKeys::<T>::get(validator).is_some_and(|key| {
                verify_pq(
                    &key,
                    &pq_attestation_message(domain, genesis, attestation),
                    signature,
                )
            })
        };
        match (proof, policy) {
            (AttestationProof::Secp256k1(signature), AttestationPolicy::SecpOnly) => {
                recover(signature, &attestation_digest(domain, genesis, attestation))
            }
            (
                AttestationProof::MlDsa65 {
                    validator,
                    signature,
                },
                AttestationPolicy::PqOnly,
            ) => pq_signed(*validator, signature).then_some(*validator),
            (AttestationProof::Hybrid { secp, pq }, _) => {
                let validator = recover(secp, &attestation_digest(domain, genesis, attestation))?;
                pq_signed(validator, pq).then_some(validator)
            }
            _ => None,
        }
    }

    /// Checks an attestation and its signature. Returns the validator and its position
    /// in the set that the attestation is checked against.
    pub fn validate_attestation(
        attestation: &Attestation,
        proof: &AttestationProof,
    ) -> Result<(H160, u8), TransactionValidityError> {
        let validator = Self::prover(attestation, proof).ok_or(InvalidTransaction::BadProof)?;
        let current = Self::authority_set(AuthorityEpoch::<T>::get());
        let position_in = |set: &AuthoritySet| -> Result<u8, TransactionValidityError> {
            set.validators
                .iter()
                .position(|member| *member == validator)
                .and_then(|position| u8::try_from(position).ok())
                .ok_or(InvalidTransaction::BadSigner.into())
        };
        let position = match attestation {
            Attestation::Order {
                bridge,
                nonce,
                body,
            } => {
                ensure!(
                    pallet_tusd::Bridges::<T>::get(bridge).is_some_and(|terms| terms.enabled),
                    InvalidTransaction::Call
                );
                ensure!(
                    *nonce >= NextOrder::<T>::get(bridge),
                    InvalidTransaction::Stale
                );
                ensure!(
                    *nonce < Self::attestable_below(*bridge),
                    InvalidTransaction::Future
                );
                ensure!(!body.is_empty(), InvalidTransaction::Call);
                let position = position_in(&current)?;
                ensure!(
                    !OrderVoters::<T>::get(bridge, nonce).contains(&validator),
                    InvalidTransaction::Stale
                );
                position
            }
            Attestation::Signature {
                bridge,
                nonce,
                signature: checkpoint,
            } => {
                let record = Outbox::<T>::get(bridge, nonce).ok_or(InvalidTransaction::Stale)?;
                ensure!(record.queued_at <= Self::now(), InvalidTransaction::Future);
                let set = Self::signing_set(*bridge, record.epoch);
                let position = position_in(&set)?;
                let signatures = Signatures::<T>::get(bridge, nonce);
                ensure!(
                    (signatures.len() as u32) < set.threshold
                        && !signatures.iter().any(|(signer, _)| *signer == position),
                    InvalidTransaction::Stale
                );
                let digest = checkpoint_digest(
                    T::HubDomain::get(),
                    Self::hook_id(),
                    record.root,
                    record.leaf,
                    record.id,
                );
                ensure!(
                    recover(checkpoint, &digest) == Some(validator),
                    InvalidTransaction::BadProof
                );
                position
            }
            Attestation::Delivered { bridge, nonce } => {
                let record = Outbox::<T>::get(bridge, nonce).ok_or(InvalidTransaction::Stale)?;
                let set = Self::signing_set(*bridge, record.epoch);
                ensure!(
                    Signatures::<T>::get(bridge, nonce).len() as u32 >= set.threshold,
                    InvalidTransaction::Future
                );
                let position = position_in(&current)?;
                ensure!(
                    !Deliveries::<T>::get(bridge, nonce).contains(&validator),
                    InvalidTransaction::Stale
                );
                position
            }
        };
        Ok((validator, position))
    }

    /// Records an attestation that [`Pallet::validate_attestation`] admitted. Returns
    /// whether it settled an order.
    pub(crate) fn record_attestation(
        attestation: Attestation,
        validator: H160,
        position: u8,
    ) -> Result<bool, DispatchError> {
        let threshold = BridgeThreshold::<T>::get();
        match attestation {
            Attestation::Order {
                bridge,
                nonce,
                body,
            } => {
                let hash = H256(keccak_256(&body));
                OrderVoters::<T>::try_mutate(bridge, nonce, |voters| voters.try_push(validator))
                    .map_err(|_| Error::<T>::TooManyAuthorities)?;
                let votes = OrderVotes::<T>::try_mutate((bridge, nonce, hash), |votes| {
                    votes.try_push(validator).map(|_| Self::counted(votes))
                })
                .map_err(|_| Error::<T>::TooManyAuthorities)?;
                if !OrderBodies::<T>::contains_key((bridge, nonce, hash)) {
                    OrderBodies::<T>::insert((bridge, nonce, hash), body);
                }
                Self::deposit_event(Event::OrderAttested {
                    bridge,
                    nonce,
                    validator,
                });
                if votes >= threshold && !ReadyOrders::<T>::contains_key(bridge, nonce) {
                    ReadyOrders::<T>::insert(bridge, nonce, hash);
                    Self::deposit_event(Event::OrderAccepted { bridge, nonce });
                    return Ok(Self::settle_next(bridge));
                }
                Ok(false)
            }
            Attestation::Signature {
                bridge,
                nonce,
                signature,
            } => {
                Signatures::<T>::try_mutate(bridge, nonce, |signatures| {
                    signatures.try_push((position, signature))
                })
                .map_err(|_| Error::<T>::TooManyAuthorities)?;
                Self::deposit_event(Event::MessageSigned {
                    bridge,
                    nonce,
                    validator,
                });
                Ok(false)
            }
            Attestation::Delivered { bridge, nonce } => {
                let confirmed = Deliveries::<T>::try_mutate(bridge, nonce, |voters| {
                    voters.try_push(validator).map(|_| Self::counted(voters))
                })
                .map_err(|_| Error::<T>::TooManyAuthorities)?;
                if threshold > 0 && confirmed >= threshold {
                    Self::finish_delivery(bridge, nonce);
                }
                Ok(false)
            }
        }
    }

    /// Settles the next order of `bridge` if the threshold attested it and the hub takes
    /// orders. Returns whether it settled one.
    pub(crate) fn settle_next(bridge: BridgeId) -> bool {
        if Paused::<T>::get() || Self::ensure_bridge_enabled(bridge).is_err() {
            return false;
        }
        let nonce = NextOrder::<T>::get(bridge);
        let Some(hash) = ReadyOrders::<T>::get(bridge, nonce) else {
            return false;
        };
        let body = OrderBodies::<T>::get((bridge, nonce, hash)).unwrap_or_default();
        let settled = with_storage_layer(|| -> DispatchResult {
            match wire::decode_order::<T::AccountId>(&body).filter(|order| order.nonce == nonce) {
                Some(order) => Self::settle_order(bridge, &order)?,
                // A body that is not an order: what its payer locked stays on the spoke,
                // for governance to return.
                None => {
                    Self::take_order(bridge, nonce)?;
                    let error = Error::<T>::InvalidRoute.into();
                    Self::deposit_event(Event::OrderRejected {
                        bridge,
                        nonce,
                        error,
                    });
                    Self::record(bridge, nonce, Outcome::Rejected { error });
                }
            }
            Ok(())
        })
        .is_ok();
        if settled {
            Self::forget_order(bridge, nonce);
        }
        settled
    }

    /// Drops what the bridge validators sent for order `nonce` of `bridge`: its votes,
    /// voters and bodies, and its place among the ready orders.
    pub(crate) fn forget_order(bridge: BridgeId, nonce: u64) {
        ReadyOrders::<T>::remove(bridge, nonce);
        let _ = OrderVotes::<T>::clear_prefix((bridge, nonce), MAX_AUTHORITIES, None);
        let _ = OrderBodies::<T>::clear_prefix((bridge, nonce), MAX_AUTHORITIES, None);
        OrderVoters::<T>::remove(bridge, nonce);
    }

    /// Takes `order`, the next of `bridge`, settles it and keeps its receipt.
    pub(crate) fn settle_order(bridge: BridgeId, order: &Order<T::AccountId>) -> DispatchResult {
        Self::take_order(bridge, order.nonce)?;
        let outcome = Self::settle(bridge, order)?;
        Self::record(bridge, order.nonce, outcome);
        Ok(())
    }

    /// Settles attested orders in sequence while `remaining` allows.
    pub(crate) fn settle_ready(remaining: Weight) -> Weight {
        let per_order = Self::settle_weight().saturating_add(T::DbWeight::get().reads(4));
        let mut used = Weight::zero();
        let bridges: Vec<BridgeId> = pallet_tusd::Bridges::<T>::iter_keys().collect();
        used = used.saturating_add(T::DbWeight::get().reads(bridges.len() as u64));
        for bridge in bridges {
            loop {
                if !remaining.all_gte(used.saturating_add(per_order)) {
                    return used;
                }
                used = used.saturating_add(T::DbWeight::get().reads(2));
                if !ReadyOrders::<T>::contains_key(bridge, NextOrder::<T>::get(bridge)) {
                    break;
                }
                used = used.saturating_add(per_order);
                if !Self::settle_next(bridge) {
                    break;
                }
            }
        }
        used
    }

    /// Puts `validators` and `threshold` in force as a new epoch. The portals learn them
    /// in a message that the set before the change signs. While there is no set yet,
    /// none is sent: a portal gets its first set when it is deployed.
    pub(crate) fn change_authorities(validators: Authorities, threshold: u32) -> DispatchResult {
        ensure!(
            validators.is_empty() || (threshold >= 1 && threshold as usize <= validators.len()),
            Error::<T>::InvalidThreshold
        );
        // A key twice would count twice on the spokes, and the zero address is no key:
        // the portals' `RailsIsm` refuses such a set, and its change would wait for good.
        ensure!(
            validators.iter().enumerate().all(|(at, validator)| {
                !validator.is_zero() && !validators.iter().take(at).any(|other| other == validator)
            }),
            Error::<T>::InvalidAuthority
        );
        let threshold = if validators.is_empty() { 0 } else { threshold };
        let had_set = !BridgeAuthorities::<T>::get().is_empty();
        // The portals take no empty set: its change would wait in the queue for good, and
        // every message behind it with it.
        ensure!(
            !had_set || !validators.is_empty(),
            Error::<T>::InvalidThreshold
        );
        let epoch = AuthorityEpoch::<T>::get().saturating_add(1);
        if had_set {
            // Every bridge to another chain: a portal that is not started yet must know
            // the set that will sign its start.
            let bridges: Vec<BridgeId> = pallet_tusd::Bridges::<T>::iter()
                .filter(|(_, terms)| terms.route.origin != OriginChain::Bittensor)
                .map(|(bridge, _)| bridge)
                .collect();
            for bridge in bridges {
                Self::enqueue(
                    bridge,
                    Message::ValidatorSet {
                        epoch,
                        validators: validators.clone(),
                        threshold,
                    },
                )?;
            }
        }
        BridgeAuthorities::<T>::put(validators.clone());
        BridgeThreshold::<T>::put(threshold);
        AuthorityEpoch::<T>::put(epoch);
        AuthoritySets::<T>::insert(
            epoch,
            AuthoritySet {
                validators: validators.clone(),
                threshold,
            },
        );
        // Every set stays: a message waits for the signatures of the set of its epoch
        // however many changes came after it. A set is at most `MAX_AUTHORITIES`
        // addresses, and the sets grow by one at each change that root makes.
        Self::deposit_event(Event::BridgeAuthoritiesSet {
            epoch,
            validators,
            threshold,
        });
        // The new set and threshold count the votes that wait: an order or a delivery
        // that they already confirm does not wait for one more vote.
        for bridge in pallet_tusd::Bridges::<T>::iter_keys().collect::<Vec<_>>() {
            Self::recount(bridge, threshold);
        }
        Ok(())
    }

    /// How many of `voters` are bridge validators of the set in force.
    pub(crate) fn counted(voters: &crate::Voters) -> u32 {
        let current = BridgeAuthorities::<T>::get();
        voters
            .iter()
            .filter(|voter| current.contains(voter))
            .count() as u32
    }

    /// Takes delivered message `nonce` of `bridge` out of the queue.
    fn finish_delivery(bridge: BridgeId, nonce: u64) {
        if Outbox::<T>::take(bridge, nonce)
            .is_some_and(|record| matches!(record.message, Message::ValidatorSet { .. }))
        {
            PendingSetChanges::<T>::mutate(bridge, |count| *count = count.saturating_sub(1));
        }
        Signatures::<T>::remove(bridge, nonce);
        Deliveries::<T>::remove(bridge, nonce);
        Pending::<T>::mutate(bridge, |pending| *pending = pending.saturating_sub(1));
        Self::deposit_event(Event::MessageDelivered { bridge, nonce });
    }

    /// Counts again the votes that wait on `bridge` with `threshold`: the orders that the
    /// set in force now accepts become ready, and the messages that it now confirms as
    /// delivered leave the queue. The orders that wait are at most the attestable window
    /// of the bridge, and the messages its queue.
    fn recount(bridge: BridgeId, threshold: u32) {
        if threshold == 0 {
            return;
        }
        // Validators that left the set lose their votes: they would hold places of the
        // bounded lists of voters, and after many changes an order could not get the
        // votes of the set in force.
        let current = BridgeAuthorities::<T>::get();
        let keep = |voters: &mut crate::Voters| voters.retain(|voter| current.contains(voter));
        let orders: Vec<u64> = OrderVoters::<T>::iter_key_prefix(bridge).collect();
        for nonce in orders {
            // A ready order that has not settled yet counts again too: what a set that
            // root removed or outvoted made ready does not settle on its votes.
            OrderVoters::<T>::mutate(bridge, nonce, keep);
            let hashes: Vec<H256> = OrderVotes::<T>::iter_key_prefix((bridge, nonce)).collect();
            for hash in hashes {
                OrderVotes::<T>::mutate_exists((bridge, nonce, hash), |votes| {
                    if let Some(voters) = votes {
                        keep(voters);
                        if voters.is_empty() {
                            *votes = None;
                        }
                    }
                });
                if !OrderVotes::<T>::contains_key((bridge, nonce, hash)) {
                    OrderBodies::<T>::remove((bridge, nonce, hash));
                }
            }
            if let Some(ready) = ReadyOrders::<T>::get(bridge, nonce) {
                // The ready body keeps its place while the set in force backs it.
                if Self::counted(&OrderVotes::<T>::get((bridge, nonce, ready))) >= threshold {
                    continue;
                }
                ReadyOrders::<T>::remove(bridge, nonce);
            }
            let accepted = OrderVotes::<T>::iter_prefix((bridge, nonce))
                .find(|(_, votes)| Self::counted(votes) >= threshold)
                .map(|(hash, _)| hash);
            if let Some(hash) = accepted {
                ReadyOrders::<T>::insert(bridge, nonce, hash);
                Self::deposit_event(Event::OrderAccepted { bridge, nonce });
            }
        }
        let waiting: Vec<u64> = Deliveries::<T>::iter_key_prefix(bridge).collect();
        for nonce in waiting {
            Deliveries::<T>::mutate(bridge, nonce, keep);
        }
        let delivered: Vec<u64> = Deliveries::<T>::iter_prefix(bridge)
            .filter(|(_, voters)| Self::counted(voters) >= threshold)
            .map(|(nonce, _)| nonce)
            .collect();
        for nonce in delivered {
            Self::finish_delivery(bridge, nonce);
        }
    }

    /// The messages to `bridge` that wait for delivery, as a relayer reads them: the
    /// Hyperlane message, the checkpoint's root and index, and the signatures in the
    /// order of the set that signs it. Only messages with the threshold of signatures.
    pub fn relayable(bridge: BridgeId) -> Vec<Relayable> {
        let Some(terms) = pallet_tusd::Bridges::<T>::get(bridge) else {
            return Vec::new();
        };
        let mut ready = Vec::new();
        for (nonce, record) in Outbox::<T>::iter_prefix(bridge) {
            let set = Self::signing_set(bridge, record.epoch);
            let mut signatures = Signatures::<T>::get(bridge, nonce).into_inner();
            if (signatures.len() as u32) < set.threshold || set.threshold == 0 {
                continue;
            }
            signatures.sort_by_key(|(position, _)| *position);
            let body = wire::encode_message(&Outbound {
                bridge,
                nonce,
                message: record.message.clone(),
            });
            let Ok(nonce32) = u32::try_from(nonce) else {
                continue;
            };
            let message = transport::hyperlane_message(
                nonce32,
                T::HubDomain::get(),
                Self::hub_sender(),
                terms.route.domain,
                terms.route.portal,
                &body,
            );
            let mut metadata =
                Vec::with_capacity(68usize.saturating_add(signatures.len().saturating_mul(65)));
            metadata.extend_from_slice(Self::hook_id().as_bytes());
            metadata.extend_from_slice(record.root.as_bytes());
            metadata.extend_from_slice(&record.leaf.to_be_bytes());
            for (_, signature) in signatures.iter().take(set.threshold as usize) {
                metadata.extend_from_slice(signature);
            }
            ready.push(Relayable {
                nonce,
                id: record.id,
                message,
                metadata,
            });
        }
        // In the order of the queue: a portal takes a change of the validators only after
        // the change before it, and a relayer that delivers in this order never trips it.
        ready.sort_by_key(|relayable| relayable.nonce);
        ready
    }
}

/// A message that a relayer can deliver: `Mailbox.process(metadata, message)`.
#[derive(Clone, Encode, Decode, Eq, PartialEq, RuntimeDebug, TypeInfo)]
pub struct Relayable {
    pub nonce: u64,
    pub id: H256,
    pub message: Vec<u8>,
    pub metadata: Vec<u8>,
}

/// The 32 bytes of an account, as a word.
fn account_word<AccountId: Encode>(account: &AccountId) -> H256 {
    let mut word = [0u8; 32];
    account.using_encoded(|bytes| {
        let length = bytes.len().min(32);
        if let (Some(to), Some(from)) = (word.get_mut(..length), bytes.get(..length)) {
            to.copy_from_slice(from);
        }
    });
    H256(word)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_empty_tree_has_the_root_of_hyperlane() {
        // MerkleLib's root of an empty tree of depth 32.
        let root = MerkleTree::default().root();
        assert_eq!(
            hex(root.as_bytes()),
            "27ae5ba08d7291c96c8cbddcc148bf48a6d68c7974b94356f53754ef6171d757"
        );
    }

    #[test]
    fn a_tree_of_one_leaf_hashes_it_with_the_zeros() {
        let mut tree = MerkleTree::default();
        let leaf = H256::repeat_byte(7);
        tree.insert(leaf).unwrap();
        let zeros = zero_hashes();
        let mut expected = leaf;
        for zero in zeros.iter() {
            expected = hash_pair(&expected, zero);
        }
        assert_eq!(tree.root(), expected);
        assert_eq!(tree.count, 1);
    }

    #[test]
    fn two_leaves_are_a_pair() {
        let mut tree = MerkleTree::default();
        let (a, b) = (H256::repeat_byte(1), H256::repeat_byte(2));
        tree.insert(a).unwrap();
        tree.insert(b).unwrap();
        let zeros = zero_hashes();
        let mut expected = hash_pair(&a, &b);
        for zero in zeros.iter().skip(1) {
            expected = hash_pair(&expected, zero);
        }
        assert_eq!(tree.root(), expected);
    }

    #[test]
    fn a_message_has_hyperlanes_layout() {
        let message = hyperlane_message(
            5,
            964,
            H256::repeat_byte(0xAA),
            84532,
            H256::repeat_byte(0xBB),
            &[1, 2, 3],
        );
        assert_eq!(message.len(), 77 + 3);
        assert_eq!(message[0], 3);
        assert_eq!(&message[1..5], &5u32.to_be_bytes());
        assert_eq!(&message[5..9], &964u32.to_be_bytes());
        assert_eq!(&message[41..45], &84532u32.to_be_bytes());
        assert_eq!(&message[77..], &[1, 2, 3]);
    }

    #[test]
    fn a_signature_recovers_its_signer() {
        sp_io::TestExternalities::default().execute_with(|| {
            let secret = libsecp256k1::SecretKey::parse(&[0x42; 32]).unwrap();
            let public = libsecp256k1::PublicKey::from_secret_key(&secret);
            let compressed = public.serialize_compressed();
            let address = address_of_compressed(&compressed).unwrap();
            let digest = checkpoint_digest(
                964,
                H256::repeat_byte(1),
                H256::repeat_byte(2),
                3,
                H256::repeat_byte(4),
            );
            let (signature, recovery) =
                libsecp256k1::sign(&libsecp256k1::Message::parse(&digest), &secret);
            let mut bytes = [0u8; 65];
            bytes[..64].copy_from_slice(&signature.serialize());
            bytes[64] = recovery.serialize() + 27;
            assert_eq!(recover(&bytes, &digest), Some(address));
            bytes[64] = 29;
            assert_eq!(recover(&bytes, &digest), None);
            // The raw recovery id, which the portal's ECDSA refuses.
            bytes[64] = recovery.serialize();
            assert_eq!(recover(&bytes, &digest), None);
            // The same signature with a high `s`: n - s, the other parity. It recovers the
            // same key, and the portal refuses it.
            bytes[64] = recovery.serialize() + 27;
            let mut high = signature;
            high.s = -high.s;
            bytes[..64].copy_from_slice(&high.serialize());
            bytes[64] = (1 - recovery.serialize()) + 27;
            assert_eq!(recover(&bytes, &digest), None);
        });
    }

    fn hex(bytes: &[u8]) -> alloc::string::String {
        bytes
            .iter()
            .map(|byte| alloc::format!("{byte:02x}"))
            .collect()
    }
}
