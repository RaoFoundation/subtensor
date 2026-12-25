//! The wire format of the canonical rails between a portal on another chain and the hub.
//!
//! Both directions are Solidity ABI encodings, so the contracts use `abi.encode` and
//! `abi.decode` and never see SCALE. This module is the only place that converts between
//! those bytes and the hub's types.
//!
//! ## An order, from a portal to the hub
//!
//! ```text
//! abi.encode(
//!     uint8   version,            // ORDER_VERSION
//!     uint64  nonce,              // the portal's sequence number of the order
//!     address payer,              // who paid on the spoke; a refund returns to it
//!     uint8   source,             // 0 stablecoin, 1 canonical TAO, 2 alpha token,
//!                                 // 3 basket token
//!     uint16  sourceNetuid,       // the subnet of an alpha token, the id of a basket,
//!                                 // else 0
//!     uint64  amount,             // of the source, with 9 decimals
//!     uint8   destination,        // 0 stablecoin, 1 canonical TAO, 2 alpha token,
//!                                 // 3 service credits, 4 tUSD on Bittensor, 5 TAO on
//!                                 // Bittensor, 6 basket token
//!     uint16  destinationNetuid,  // the subnet of an alpha token or of credits, the id
//!                                 // of a basket, else 0
//!     bytes32 recipient,          // 0..2 and 6: an address, left-padded; 3: the
//!                                 // service's account; 4, 5: an account on Bittensor
//!     address beneficiary,        // 3: the address the credits are for, else 0
//!     uint64  minOut,             // the least of the destination the payer accepts
//!     uint64  deadline            // Unix seconds after which the order is refunded
//! )
//! ```
//!
//! Twelve words. An order has one encoding: a field that its kinds do not use must be
//! zero, and every value must fit its type. Anything else does not decode.
//!
//! ## A message, from the hub to a portal
//!
//! ```text
//! abi.encode(uint8 kind = 1, uint64 nonce, uint8 asset, uint16 netuid, address to,
//!            uint64 amount, bool answersOrder, uint64 order, bool refund, uint128 rate,
//!            uint64 orderLimit)
//! abi.encode(uint8 kind = 2, uint64 nonce, uint16 netuid, address token,
//!            string name, string symbol)
//! abi.encode(uint8 kind = 3, uint64 nonce, uint64 orderLimit)
//! abi.encode(uint8 kind = 4, uint64 nonce, uint64 version, uint64 escrowCap,
//!            uint64 perMessage, uint64 chainHourly, uint64 netuidHourly,
//!            uint64 minDeposit, uint64 basketHourly)
//! abi.encode(uint8 kind = 5, uint64 nonce, uint64 version, uint16 netuid, bool own,
//!            uint64 hourly)
//! abi.encode(uint8 kind = 6, uint64 nonce, uint16 netuid, address to, uint64 amount)
//! abi.encode(uint8 kind = 7, uint64 nonce, uint16 basket, address token,
//!            string name, string symbol)
//! abi.encode(uint8 kind = 8, uint64 nonce, uint32 epoch, uint32 threshold,
//!            address[] validators)
//! abi.encode(uint8 kind = 9, uint64 nonce)
//! ```
//!
//! `kind` 1 pays `amount` of an asset to `to`; `kind` 2 creates a subnet's alpha token.
//! `asset` and `netuid` name an asset as `source` and `sourceNetuid` do in an order.
//! `orderLimit` is the order limit of the portal's bridge: the portal may send the orders
//! whose nonce is below it. It is a total, not a number of new orders, so the portal
//! keeps the highest that it has seen. `kind` 1 brings it with a payment, and `kind` 3
//! brings it alone.
//!
//! `kind` 4 brings the limits of the portal's chain, in dollars with 9 decimals, and
//! `kind` 5 the hourly rate of one subnet: its own if `own` is set, and otherwise the
//! rate that the chain's limits give every subnet (`hourly` is then zero). `version`
//! counts the changes of the chain's limits on the hub, so the portal keeps what has the
//! highest. The hub's cap on what a chain has outstanding of one basket is not in the
//! message: a portal cannot value shares, so only the hub applies it. `kind` 6 is
//! reserved for lock-and-mint: the hub sends none, and a portal refuses it. `kind` 7
//! creates the token of a validator basket, as `kind` 2 creates a subnet's alpha token.
//! `kind` 8 brings a new set of bridge validators and its threshold: the portal's security
//! module checks the messages after this one against it. `kind` 9 starts the portal.

use alloc::vec::Vec;

use codec::{Decode, Encode};

use crate::{Destination, Message, Order, Outbound, SpokeAsset};
use sp_core::{H160, H256};
use subtensor_runtime_common::{NetUid, Token};

/// The version of the order encoding this runtime reads.
pub const ORDER_VERSION: u8 = 1;
/// The length of an encoded order: twelve words.
pub const ORDER_LEN: usize = 384;
/// The `kind` of a message that pays an asset out.
pub const KIND_CREDIT: u8 = 1;
/// The `kind` of a message that creates an alpha token.
pub const KIND_REGISTER_TOKEN: u8 = 2;
/// The `kind` of a message that only brings the order limit.
pub const KIND_ORDER_LIMIT: u8 = 3;
/// The `kind` of a message that brings the limits of the portal's chain.
pub const KIND_LIMITS: u8 = 4;
/// The `kind` of a message that brings the hourly rate of one subnet.
pub const KIND_NETUID_LIMIT: u8 = 5;
/// The `kind` of a message that mints wrapped gamma. Reserved: the hub sends none.
pub const KIND_MINT_GAMMA: u8 = 6;
/// The `kind` of a message that creates the token of a validator basket.
pub const KIND_REGISTER_BASKET: u8 = 7;
/// The `kind` of a message that brings a new set of bridge validators.
pub const KIND_VALIDATOR_SET: u8 = 8;
/// The `kind` of a message that starts a portal.
pub const KIND_START: u8 = 9;
/// The `kind` of a message that gives an alpha token the name its subnet published.
pub const KIND_RENAME_TOKEN: u8 = 10;
/// The `kind` of the totals of a vault: what it holds and the shares that divide it.
pub const KIND_TOTALS: u8 = 11;
/// The validators of a basket and their weights, for explorers: `Wire.KIND_BASKET`.
pub const KIND_BASKET: u8 = 12;

const WORD: usize = 32;

/// Reads the words of an encoding, each strictly as its type.
struct Words<'a>(core::slice::ChunksExact<'a, u8>);

impl<'a> Words<'a> {
    fn word(&mut self) -> Option<&'a [u8]> {
        self.0.next()
    }

    /// An unsigned integer of `bytes` bytes: the rest of the word must be zero.
    fn uint(&mut self, bytes: usize) -> Option<u64> {
        let (padding, value) = self.word()?.split_at_checked(WORD.checked_sub(bytes)?)?;
        if padding.iter().any(|byte| *byte != 0) {
            return None;
        }
        let mut buffer = [0u8; 8];
        buffer
            .get_mut(8usize.checked_sub(bytes)?..)?
            .copy_from_slice(value);
        Some(u64::from_be_bytes(buffer))
    }

    fn address(&mut self) -> Option<H160> {
        address(self.word()?)
    }

    fn bytes32(&mut self) -> Option<[u8; 32]> {
        self.word()?.try_into().ok()
    }
}

/// The address in a word: its upper twelve bytes must be zero.
fn address(word: &[u8]) -> Option<H160> {
    let (padding, value) = word.split_at_checked(12)?;
    padding
        .iter()
        .all(|byte| *byte == 0)
        .then(|| H160::from_slice(value))
}

fn asset(kind: u64, netuid: u16) -> Option<SpokeAsset> {
    match (kind, netuid) {
        (0, 0) => Some(SpokeAsset::Stable),
        (1, 0) => Some(SpokeAsset::Tao),
        (2, netuid) => Some(SpokeAsset::Alpha(NetUid::from(netuid))),
        // For a basket the second field is the basket's id.
        (3, basket) => Some(SpokeAsset::Basket(basket)),
        _ => None,
    }
}

fn asset_code(asset: SpokeAsset) -> (u8, u16) {
    match asset {
        SpokeAsset::Stable => (0, 0),
        SpokeAsset::Tao => (1, 0),
        SpokeAsset::Alpha(netuid) => (2, netuid.into()),
        SpokeAsset::Basket(basket) => (3, basket),
    }
}

/// Decodes an order. `None` if `body` is not the one encoding of an order.
pub fn decode_order<AccountId: Decode>(body: &[u8]) -> Option<Order<AccountId>> {
    if body.len() != ORDER_LEN {
        return None;
    }
    let mut words = Words(body.chunks_exact(WORD));
    if words.uint(1)? != u64::from(ORDER_VERSION) {
        return None;
    }
    let nonce = words.uint(8)?;
    let payer = words.address()?;
    let source_kind = words.uint(1)?;
    let source_netuid = u16::try_from(words.uint(2)?).ok()?;
    // A deposit of the stablecoin names in that field the coin that it paid in: the
    // place of the coin in the vault's list, from one.
    let (source, coin) = match source_kind {
        0 => (SpokeAsset::Stable, source_netuid),
        kind => (asset(kind, source_netuid)?, 0),
    };
    let amount = words.uint(8)?;
    let destination_kind = words.uint(1)?;
    let destination_netuid = u16::try_from(words.uint(2)?).ok()?;
    let recipient = words.bytes32()?;
    let beneficiary = words.address()?;
    let min_out = words.uint(8)?;
    let deadline = words.uint(8)?;

    let netuid = NetUid::from(destination_netuid);
    let destination = match (destination_kind, destination_netuid, beneficiary.is_zero()) {
        // The netuid field names the coin to pay in: from one, or zero for the
        // recipient's choice on the spoke.
        (0, coin, true) => Destination::Stable {
            to: address(&recipient)?,
            coin,
        },
        (1, 0, true) => Destination::Tao {
            to: address(&recipient)?,
        },
        (2, _, true) => Destination::Alpha {
            netuid,
            to: address(&recipient)?,
        },
        (3, _, _) => Destination::Credits {
            netuid,
            service: account(recipient)?,
            beneficiary,
        },
        (4, 0, true) => Destination::NativeTusd {
            to: account(recipient)?,
        },
        (5, 0, true) => Destination::NativeTao {
            to: account(recipient)?,
        },
        // The product "Basket": an order with this destination is the message that
        // buys a basket. The netuid field carries the basket's id.
        (6, basket, true) => Destination::Basket {
            basket,
            to: address(&recipient)?,
        },
        // The portal's own order of the vault's interest: nothing but the kind.
        (7, 0, true) if recipient == [0u8; 32] => Destination::Interest,
        _ => return None,
    };
    Some(Order {
        nonce,
        payer,
        source,
        coin,
        amount,
        destination,
        min_out,
        deadline,
    })
}

/// An account on Bittensor from the 32 bytes of a word.
fn account<AccountId: Decode>(bytes: [u8; 32]) -> Option<AccountId> {
    AccountId::decode(&mut &bytes[..]).ok()
}

/// The 32 bytes of an account on Bittensor.
fn account_bytes<AccountId: Encode>(account: &AccountId) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    account.using_encoded(|encoded| {
        let length = encoded.len().min(32);
        if let (Some(to), Some(from)) = (bytes.get_mut(..length), encoded.get(..length)) {
            to.copy_from_slice(from);
        }
    });
    bytes
}

/// Writes the words of an encoding.
/// A 64-bit amount of a packed entry. No amount of the hub exceeds it.
fn saturate(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[derive(Default)]
struct Encoder(Vec<u8>);

impl Encoder {
    fn uint(mut self, value: u128) -> Self {
        self.0.extend_from_slice(&[0u8; 16]);
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }

    fn address(mut self, value: H160) -> Self {
        self.0.extend_from_slice(&[0u8; 12]);
        self.0.extend_from_slice(value.as_bytes());
        self
    }

    fn bytes32(mut self, value: [u8; 32]) -> Self {
        self.0.extend_from_slice(&value);
        self
    }

    /// The tail of a `string`: its length, then its bytes padded to whole words.
    fn string(mut self, value: &[u8]) -> Self {
        self = self.uint(value.len() as u128);
        self.0.extend_from_slice(value);
        self.0.resize(self.0.len().next_multiple_of(WORD), 0);
        self
    }
}

/// The words a `string` of `length` bytes takes in a tail, in bytes.
fn string_len(length: usize) -> usize {
    WORD.saturating_add(length.next_multiple_of(WORD))
}

/// Encodes an order as a portal does. The hub only decodes orders; this is for clients and
/// tests.
pub fn encode_order<AccountId: Encode>(order: &Order<AccountId>) -> Vec<u8> {
    let (source, source_netuid) = match order.source {
        SpokeAsset::Stable => (0, order.coin),
        asset => asset_code(asset),
    };
    let padded = |to: &H160| H256::from(*to).0;
    let (kind, netuid, recipient, beneficiary) = match &order.destination {
        Destination::Stable { to, coin } => (0, *coin, padded(to), H160::zero()),
        Destination::Tao { to } => (1, 0, padded(to), H160::zero()),
        Destination::Alpha { netuid, to } => (2, u16::from(*netuid), padded(to), H160::zero()),
        Destination::Credits {
            netuid,
            service,
            beneficiary,
        } => (3, u16::from(*netuid), account_bytes(service), *beneficiary),
        Destination::NativeTusd { to } => (4, 0, account_bytes(to), H160::zero()),
        Destination::NativeTao { to } => (5, 0, account_bytes(to), H160::zero()),
        Destination::Basket { basket, to } => (6, *basket, padded(to), H160::zero()),
        Destination::Interest => (7, 0, [0u8; 32], H160::zero()),
    };
    Encoder::default()
        .uint(ORDER_VERSION.into())
        .uint(order.nonce.into())
        .address(order.payer)
        .uint(source.into())
        .uint(source_netuid.into())
        .uint(order.amount.into())
        .uint(kind)
        .uint(netuid.into())
        .bytes32(recipient)
        .address(beneficiary)
        .uint(order.min_out.into())
        .uint(order.deadline.into())
        .0
}

/// Encodes a message of the hub for its portal.
pub fn encode_message(outbound: &Outbound) -> Vec<u8> {
    match &outbound.message {
        Message::Credit {
            asset,
            to,
            amount,
            order,
            refund,
            rate,
            order_limit,
            coin,
        } => {
            // For the stablecoin the netuid field names the coin to pay in.
            let (asset, netuid) = match asset {
                SpokeAsset::Stable => (0, *coin),
                asset => asset_code(*asset),
            };
            Encoder::default()
                .uint(KIND_CREDIT.into())
                .uint(outbound.nonce.into())
                .uint(asset.into())
                .uint(netuid.into())
                .address(*to)
                .uint((*amount).into())
                .uint(order.is_some().into())
                .uint(order.unwrap_or_default().into())
                .uint((*refund).into())
                .uint(*rate)
                .uint((*order_limit).into())
                .0
        }
        Message::RegisterToken {
            netuid,
            token,
            name,
            symbol,
        } => {
            // Six words of head; the two strings follow, each at its offset.
            let name_at = WORD.saturating_mul(6);
            let symbol_at = name_at.saturating_add(string_len(name.len()));
            Encoder::default()
                .uint(KIND_REGISTER_TOKEN.into())
                .uint(outbound.nonce.into())
                .uint(u16::from(*netuid).into())
                .address(*token)
                .uint(name_at as u128)
                .uint(symbol_at as u128)
                .string(name)
                .string(symbol)
                .0
        }
        Message::OrderLimit { limit } => {
            Encoder::default()
                .uint(KIND_ORDER_LIMIT.into())
                .uint(outbound.nonce.into())
                .uint((*limit).into())
                .0
        }
        Message::Limits { version, limits } => {
            Encoder::default()
                .uint(KIND_LIMITS.into())
                .uint(outbound.nonce.into())
                .uint((*version).into())
                .uint(limits.escrow_cap.to_u64().into())
                .uint(limits.per_message.to_u64().into())
                .uint(limits.chain_hourly.to_u64().into())
                .uint(limits.netuid_hourly.to_u64().into())
                .uint(limits.min_deposit.to_u64().into())
                .uint(limits.basket_hourly.to_u64().into())
                .0
        }
        Message::NetuidLimit {
            version,
            netuid,
            hourly,
        } => {
            Encoder::default()
                .uint(KIND_NETUID_LIMIT.into())
                .uint(outbound.nonce.into())
                .uint((*version).into())
                .uint(u16::from(*netuid).into())
                .uint(hourly.is_some().into())
                .uint(hourly.unwrap_or_default().to_u64().into())
                .0
        }
        Message::MintGamma { netuid, to, amount } => {
            Encoder::default()
                .uint(KIND_MINT_GAMMA.into())
                .uint(outbound.nonce.into())
                .uint(u16::from(*netuid).into())
                .address(*to)
                .uint((*amount).into())
                .0
        }
        Message::RegisterBasket {
            basket,
            token,
            name,
            symbol,
        } => {
            // As a token registration: six words of head, and the two strings.
            let name_at = WORD.saturating_mul(6);
            let symbol_at = name_at.saturating_add(string_len(name.len()));
            Encoder::default()
                .uint(KIND_REGISTER_BASKET.into())
                .uint(outbound.nonce.into())
                .uint((*basket).into())
                .address(*token)
                .uint(name_at as u128)
                .uint(symbol_at as u128)
                .string(name)
                .string(symbol)
                .0
        }
        Message::ValidatorSet {
            epoch,
            validators,
            threshold,
        } => {
            // Five words of head; the array follows at its offset.
            let mut encoder = Encoder::default()
                .uint(KIND_VALIDATOR_SET.into())
                .uint(outbound.nonce.into())
                .uint((*epoch).into())
                .uint((*threshold).into())
                .uint(WORD.saturating_mul(5) as u128)
                .uint(validators.len() as u128);
            for validator in validators.iter() {
                encoder = encoder.address(*validator);
            }
            encoder.0
        }
        Message::Start => {
            Encoder::default()
                .uint(KIND_START.into())
                .uint(outbound.nonce.into())
                .0
        }
        Message::BasketComposition { basket, validators } => {
            // Three words of head, then each validator packed in 36 bytes: its hotkey and
            // its weight in millionths, a big-endian `uint32`.
            let mut body = Encoder::default()
                .uint(KIND_BASKET.into())
                .uint(outbound.nonce.into())
                .uint((*basket).into())
                .0;
            for (validator, weight) in validators.iter() {
                body.extend_from_slice(validator.as_bytes());
                body.extend_from_slice(&weight.deconstruct().to_be_bytes());
            }
            body
        }
        Message::Totals { entries } => {
            // Two words of head, then each token packed in 19 bytes: the asset (1), the
            // netuid or the basket (2), the stake (8) and the shares (8), big-endian. Both
            // amounts have 9 decimals and fit 64 bits: all of an asset's supply does.
            let mut body = Encoder::default()
                .uint(KIND_TOTALS.into())
                .uint(outbound.nonce.into())
                .0;
            for entry in entries.iter() {
                let (asset, netuid) = asset_code(entry.asset);
                body.push(asset);
                body.extend_from_slice(&netuid.to_be_bytes());
                body.extend_from_slice(&saturate(entry.stake).to_be_bytes());
                body.extend_from_slice(&saturate(entry.shares).to_be_bytes());
            }
            body
        }
        Message::RenameToken { netuid, name } => {
            // Four words of head; the name follows.
            Encoder::default()
                .uint(KIND_RENAME_TOKEN.into())
                .uint(outbound.nonce.into())
                .uint(u16::from(*netuid).into())
                .uint(WORD.saturating_mul(4) as u128)
                .string(name)
                .0
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::unwrap_used)]

    use super::*;
    use frame_support::BoundedVec;
    use precompile_utils::{
        prelude::{Address, UnboundedString},
        solidity::encode_arguments,
    };
    use sp_runtime::Permill;
    use subtensor_runtime_common::{TusdBalance, rails::ChainLimits};

    type Account = [u8; 32];

    fn order(destination: Destination<Account>) -> Order<Account> {
        Order {
            nonce: 7,
            payer: H160::repeat_byte(0xAA),
            source: SpokeAsset::Stable,
            coin: 0,
            amount: 250_000_000_000,
            destination,
            min_out: 1_000,
            deadline: 1_900_000_000,
        }
    }

    fn destinations() -> Vec<Destination<Account>> {
        let to = H160::repeat_byte(0xBB);
        vec![
            Destination::Interest,
            Destination::Stable { to, coin: 0 },
            Destination::Tao { to },
            Destination::Alpha {
                netuid: NetUid::from(64),
                to,
            },
            Destination::Credits {
                netuid: NetUid::from(51),
                service: [0xCC; 32],
                beneficiary: to,
            },
            Destination::NativeTusd { to: [0xDD; 32] },
            Destination::NativeTao { to: [0xEE; 32] },
            Destination::Basket { basket: 7, to },
            Destination::Basket {
                basket: u16::MAX,
                to,
            },
        ]
    }

    #[test]
    fn every_order_round_trips() {
        for destination in destinations() {
            for source in [
                SpokeAsset::Stable,
                SpokeAsset::Tao,
                SpokeAsset::Alpha(NetUid::from(1)),
                SpokeAsset::Alpha(NetUid::from(u16::MAX)),
                SpokeAsset::Basket(0),
                SpokeAsset::Basket(u16::MAX),
            ] {
                let mut order = order(destination.clone());
                order.source = source;
                let body = encode_order(&order);
                assert_eq!(body.len(), ORDER_LEN);
                assert_eq!(decode_order::<Account>(&body), Some(order));
            }
        }
        // The largest values fit.
        let mut largest = order(Destination::NativeTao { to: [0xFF; 32] });
        largest.nonce = u64::MAX;
        largest.amount = u64::MAX;
        largest.min_out = u64::MAX;
        largest.deadline = u64::MAX;
        assert_eq!(
            decode_order::<Account>(&encode_order(&largest)),
            Some(largest)
        );
    }

    /// The encoder is `abi.encode` of the twelve fields: a contract that encodes an order
    /// with Solidity produces these bytes.
    #[test]
    fn an_order_is_the_abi_encoding_of_its_fields() {
        let order = order(Destination::Credits {
            netuid: NetUid::from(51),
            service: [0xCC; 32],
            beneficiary: H160::repeat_byte(0xBB),
        });
        let expected = encode_arguments((
            ORDER_VERSION,
            7u64,
            Address(H160::repeat_byte(0xAA)),
            0u8,
            0u16,
            250_000_000_000u64,
            3u8,
            51u16,
            H256::repeat_byte(0xCC),
            Address(H160::repeat_byte(0xBB)),
            1_000u64,
            1_900_000_000u64,
        ));
        assert_eq!(encode_order(&order), expected);
    }

    #[test]
    fn an_order_of_the_wrong_length_or_version_does_not_decode() {
        let body = encode_order(&order(Destination::Stable {
            to: H160::repeat_byte(0xBB),
            coin: 0,
        }));
        assert!(decode_order::<Account>(&body).is_some());
        assert_eq!(decode_order::<Account>(&body[..ORDER_LEN - 1]), None);
        assert_eq!(
            decode_order::<Account>(&[body.clone(), vec![0]].concat()),
            None
        );
        assert_eq!(
            decode_order::<Account>(&[body.clone(), vec![0; 32]].concat()),
            None
        );
        assert_eq!(decode_order::<Account>(&[]), None);
        for version in [0u8, 2, 255] {
            let mut other = body.clone();
            other[31] = version;
            assert_eq!(decode_order::<Account>(&other), None);
        }
    }

    /// One order, one encoding: a value that overflows its type, or a field that the
    /// order's kinds do not use, makes the bytes something else than an order.
    #[test]
    fn an_order_has_one_encoding() {
        // The byte just above each field's type, by word.
        let widths = [1usize, 8, 20, 1, 2, 8, 1, 2, 32, 20, 8, 8];
        for destination in destinations() {
            let body = encode_order(&order(destination));
            for (word, width) in widths.iter().enumerate() {
                if *width == 32 {
                    continue;
                }
                let mut dirty = body.clone();
                dirty[word * 32 + 31 - width] = 1;
                assert_eq!(decode_order::<Account>(&dirty), None, "word {word}");
            }
        }

        let set = |body: &[u8], word: usize, value: u8| {
            let mut changed = body.to_vec();
            changed[word * 32 + 31] = value;
            changed
        };
        let stable = encode_order(&order(Destination::Stable {
            to: H160::repeat_byte(0xBB),
            coin: 0,
        }));
        // The stablecoin names its coin in the netuid fields: the deposit's coin, and the
        // coin to pay in.
        let coins = decode_order::<Account>(&set(&set(&stable, 4, 1), 7, 2)).unwrap();
        assert_eq!(coins.coin, 1);
        assert_eq!(
            coins.destination,
            Destination::Stable {
                to: H160::repeat_byte(0xBB),
                coin: 2
            }
        );
        assert_eq!(encode_order(&coins), set(&set(&stable, 4, 1), 7, 2));
        // A netuid on a source or a destination that has none.
        let tao = encode_order(&order(Destination::Tao {
            to: H160::repeat_byte(0xBB),
        }));
        assert_eq!(decode_order::<Account>(&set(&tao, 7, 1)), None);
        // A beneficiary on an order that buys no credits.
        assert_eq!(decode_order::<Account>(&set(&stable, 9, 1)), None);
        // An address with bytes above its twenty.
        let mut wide = stable.clone();
        wide[8 * 32] = 1;
        assert_eq!(decode_order::<Account>(&wide), None);
        // Kinds that do not exist.
        assert_eq!(decode_order::<Account>(&set(&stable, 3, 4)), None);
        assert_eq!(decode_order::<Account>(&set(&stable, 6, 7)), None);
        // A basket's id is any number, zero too.
        assert_eq!(
            decode_order::<Account>(&set(&stable, 3, 3)).map(|order| order.source),
            Some(SpokeAsset::Basket(0))
        );
        // An account on Bittensor may be any 32 bytes; an address may not.
        for kind in [4u8, 5] {
            let mut native = set(&stable, 6, kind);
            native[8 * 32] = 1;
            assert!(decode_order::<Account>(&native).is_some());
        }
    }

    #[test]
    fn a_payment_in_the_stablecoin_names_its_coin_in_the_netuid_field() {
        let to = H160::repeat_byte(0xBB);
        let body = encode_message(&Outbound {
            bridge: 8453,
            nonce: 9,
            message: Message::Credit {
                asset: SpokeAsset::Stable,
                to,
                amount: 7,
                order: None,
                refund: true,
                rate: 0,
                order_limit: 5,
                coin: 2,
            },
        });
        assert_eq!(
            body,
            encode_arguments((
                KIND_CREDIT,
                9u64,
                0u8,
                2u16,
                Address(to),
                7u64,
                false,
                0u64,
                true,
                0u128,
                5u64,
            ))
        );
    }

    /// As `Wire.decodeTotals` reads it: the kind and the nonce in two words, then each
    /// token packed in 19 bytes.
    #[test]
    fn totals_are_packed_in_19_bytes_a_token() {
        let entry = |asset, stake, shares| crate::TotalsEntry {
            asset,
            stake,
            shares,
        };
        let totals = Outbound {
            bridge: 8453,
            nonce: 4,
            message: Message::Totals {
                entries: BoundedVec::truncate_from(vec![
                    entry(SpokeAsset::Tao, 110, 100),
                    entry(SpokeAsset::Alpha(NetUid::from(64)), 7, 5),
                ]),
            },
        };
        let mut expected = encode_arguments((KIND_TOTALS, 4u64));
        for (asset, netuid, stake, shares) in [(1u8, 0u16, 110u64, 100u64), (2, 64, 7, 5)] {
            expected.push(asset);
            expected.extend_from_slice(&netuid.to_be_bytes());
            expected.extend_from_slice(&stake.to_be_bytes());
            expected.extend_from_slice(&shares.to_be_bytes());
        }
        let body = encode_message(&totals);
        assert_eq!(body.len(), 64 + 2 * 19);
        assert_eq!(body, expected);
    }

    /// As `Wire.decodeBasket` reads it: the kind, the nonce and the basket in three words,
    /// then each validator packed in 36 bytes.
    #[test]
    fn a_basket_composition_is_packed_in_36_bytes_a_validator() {
        let message = Outbound {
            bridge: 8453,
            nonce: 6,
            message: Message::BasketComposition {
                basket: 3,
                validators: BoundedVec::truncate_from(vec![
                    (H256::repeat_byte(1), Permill::from_percent(60)),
                    (H256::repeat_byte(2), Permill::from_percent(40)),
                ]),
            },
        };
        let mut expected = encode_arguments((KIND_BASKET, 6u64, 3u16));
        for (hotkey, weight) in [(1u8, 600_000u32), (2, 400_000)] {
            expected.extend_from_slice(&[hotkey; 32]);
            expected.extend_from_slice(&weight.to_be_bytes());
        }
        let body = encode_message(&message);
        assert_eq!(body.len(), 96 + 2 * 36);
        assert_eq!(body, expected);
    }

    #[test]
    fn a_credit_is_the_abi_encoding_of_its_fields() {
        let to = H160::repeat_byte(0xBB);
        let credit = |asset, order, refund, rate| Outbound {
            bridge: 8453,
            nonce: 9,
            message: Message::Credit {
                asset,
                to,
                amount: 123_456_789,
                order,
                refund,
                rate,
                order_limit: 5,
                coin: 0,
            },
        };
        let expected = |asset: u8, netuid: u16, answers: bool, order: u64, refund: bool, rate| {
            encode_arguments((
                KIND_CREDIT,
                9u64,
                asset,
                netuid,
                Address(to),
                123_456_789u64,
                answers,
                order,
                refund,
                rate,
                5u64,
            ))
        };
        assert_eq!(
            encode_message(&credit(SpokeAsset::Stable, Some(4), true, 0)),
            expected(0, 0, true, 4, true, 0u128)
        );
        assert_eq!(
            encode_message(&credit(SpokeAsset::Tao, None, false, 0)),
            expected(1, 0, false, 0, false, 0u128)
        );
        assert_eq!(
            encode_message(&credit(
                SpokeAsset::Alpha(NetUid::from(64)),
                Some(0),
                false,
                u128::MAX
            )),
            expected(2, 64, true, 0, false, u128::MAX)
        );
        // Eleven words.
        assert_eq!(
            encode_message(&credit(SpokeAsset::Tao, None, false, 0)).len(),
            352
        );
    }

    #[test]
    fn a_token_registration_is_the_abi_encoding_of_its_fields() {
        for (name, symbol) in [
            ("Chutes", "CHUTES"),
            ("", ""),
            // Thirty-two bytes fill a word; thirty-three start another.
            ("a name of thirty-two bytes long!", "BLOCKMACHIN"),
            ("a name of thirty-three bytes long", "X"),
            ("τ-vanta", "VANTA"),
        ] {
            let outbound = Outbound {
                bridge: 8453,
                nonce: 3,
                message: Message::RegisterToken {
                    netuid: NetUid::from(64),
                    token: H160::repeat_byte(0x64),
                    name: name.as_bytes().to_vec().try_into().unwrap(),
                    symbol: symbol.as_bytes().to_vec().try_into().unwrap(),
                },
            };
            let expected = encode_arguments((
                KIND_REGISTER_TOKEN,
                3u64,
                64u16,
                Address(H160::repeat_byte(0x64)),
                UnboundedString::from(name),
                UnboundedString::from(symbol),
            ));
            assert_eq!(encode_message(&outbound), expected, "{name}");
        }
    }

    /// The bytes the contracts' tests decode: `contracts/evm/test/Wire.t.sol` holds the
    /// same vectors.
    #[test]
    fn golden_vectors() {
        let order = order(Destination::Alpha {
            netuid: NetUid::from(64),
            to: H160::repeat_byte(0xBB),
        });
        assert_eq!(
            hex::encode(encode_order(&order)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000001",
                "0000000000000000000000000000000000000000000000000000000000000007",
                "000000000000000000000000aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000003a35294400",
                "0000000000000000000000000000000000000000000000000000000000000002",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "00000000000000000000000000000000000000000000000000000000000003e8",
                "00000000000000000000000000000000000000000000000000000000713fb300",
            )
        );
        let credit = Outbound {
            bridge: 8453,
            nonce: 9,
            message: Message::Credit {
                asset: SpokeAsset::Alpha(NetUid::from(64)),
                to: H160::repeat_byte(0xBB),
                amount: 123_456_789,
                order: Some(7),
                refund: false,
                rate: 1_100_000_000_000_000_000,
                order_limit: 2,
                coin: 0,
            },
        };
        assert_eq!(
            hex::encode(encode_message(&credit)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000001",
                "0000000000000000000000000000000000000000000000000000000000000009",
                "0000000000000000000000000000000000000000000000000000000000000002",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "000000000000000000000000bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "00000000000000000000000000000000000000000000000000000000075bcd15",
                "0000000000000000000000000000000000000000000000000000000000000001",
                "0000000000000000000000000000000000000000000000000000000000000007",
                "0000000000000000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000f43fc2c04ee0000",
                "0000000000000000000000000000000000000000000000000000000000000002",
            )
        );
        let rename = Outbound {
            bridge: 8453,
            nonce: 11,
            message: Message::RenameToken {
                netuid: NetUid::from(64),
                name: b"Chutes".to_vec().try_into().unwrap(),
            },
        };
        assert_eq!(
            hex::encode(encode_message(&rename)),
            concat!(
                "000000000000000000000000000000000000000000000000000000000000000a",
                "000000000000000000000000000000000000000000000000000000000000000b",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "0000000000000000000000000000000000000000000000000000000000000080",
                "0000000000000000000000000000000000000000000000000000000000000006",
                "4368757465730000000000000000000000000000000000000000000000000000",
            )
        );
        let register = Outbound {
            bridge: 8453,
            nonce: 3,
            message: Message::RegisterToken {
                netuid: NetUid::from(64),
                token: H160::repeat_byte(0x64),
                name: b"Chutes".to_vec().try_into().unwrap(),
                symbol: b"CHUTES".to_vec().try_into().unwrap(),
            },
        };
        assert_eq!(
            hex::encode(encode_message(&register)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000002",
                "0000000000000000000000000000000000000000000000000000000000000003",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "0000000000000000000000006464646464646464646464646464646464646464",
                "00000000000000000000000000000000000000000000000000000000000000c0",
                "0000000000000000000000000000000000000000000000000000000000000100",
                "0000000000000000000000000000000000000000000000000000000000000006",
                "4368757465730000000000000000000000000000000000000000000000000000",
                "0000000000000000000000000000000000000000000000000000000000000006",
                "4348555445530000000000000000000000000000000000000000000000000000",
            )
        );
        let order_limit = Outbound {
            bridge: 8453,
            nonce: 11,
            message: Message::OrderLimit { limit: 64 },
        };
        assert_eq!(
            hex::encode(encode_message(&order_limit)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000003",
                "000000000000000000000000000000000000000000000000000000000000000b",
                "0000000000000000000000000000000000000000000000000000000000000040",
            )
        );
        // The limits of a chain until the admin sets others: 50,000 dollars in escrow,
        // 2,000 a message, 5,000 an hour for the chain and 2,000 for a subnet.
        let limits = Outbound {
            bridge: 8453,
            nonce: 13,
            message: Message::Limits {
                version: 2,
                limits: ChainLimits::PHASE_ONE,
            },
        };
        assert_eq!(
            hex::encode(encode_message(&limits)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000004",
                "000000000000000000000000000000000000000000000000000000000000000d",
                "0000000000000000000000000000000000000000000000000000000000000002",
                "00000000000000000000000000000000000000000000000000002d79883d2000",
                "000000000000000000000000000000000000000000000000000001d1a94a2000",
                "0000000000000000000000000000000000000000000000000000048c27395000",
                "000000000000000000000000000000000000000000000000000001d1a94a2000",
                "000000000000000000000000000000000000000000000000000000012a05f200",
                "000000000000000000000000000000000000000000000000000001d1a94a2000",
            )
        );
        let netuid_limit = Outbound {
            bridge: 8453,
            nonce: 14,
            message: Message::NetuidLimit {
                version: 3,
                netuid: NetUid::from(64),
                hourly: Some(TusdBalance::new(500_000_000_000)),
            },
        };
        assert_eq!(
            hex::encode(encode_message(&netuid_limit)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000005",
                "000000000000000000000000000000000000000000000000000000000000000e",
                "0000000000000000000000000000000000000000000000000000000000000003",
                "0000000000000000000000000000000000000000000000000000000000000040",
                "0000000000000000000000000000000000000000000000000000000000000001",
                "000000000000000000000000000000000000000000000000000000746a528800",
            )
        );
    }

    #[test]
    fn limits_are_the_abi_encoding_of_their_fields() {
        let limits = ChainLimits {
            escrow_cap: TusdBalance::new(u64::MAX),
            per_message: TusdBalance::new(1),
            chain_hourly: TusdBalance::new(2),
            netuid_hourly: TusdBalance::new(3),
            min_deposit: TusdBalance::new(4),
            basket_hourly: TusdBalance::new(5),
            // Not on the wire: only the hub applies it.
            basket_cap: TusdBalance::new(6),
        };
        let outbound = |message| Outbound {
            bridge: 8453,
            nonce: 21,
            message,
        };
        assert_eq!(
            encode_message(&outbound(Message::Limits {
                version: u64::MAX,
                limits
            })),
            encode_arguments((
                KIND_LIMITS,
                21u64,
                u64::MAX,
                u64::MAX,
                1u64,
                2u64,
                3u64,
                4u64,
                5u64
            ))
        );
        // A rate of the subnet's own, and none: the rate of the chain's limits.
        assert_eq!(
            encode_message(&outbound(Message::NetuidLimit {
                version: 5,
                netuid: NetUid::from(u16::MAX),
                hourly: Some(TusdBalance::new(7)),
            })),
            encode_arguments((KIND_NETUID_LIMIT, 21u64, 5u64, u16::MAX, true, 7u64))
        );
        assert_eq!(
            encode_message(&outbound(Message::NetuidLimit {
                version: 5,
                netuid: NetUid::from(1),
                hourly: None,
            })),
            encode_arguments((KIND_NETUID_LIMIT, 21u64, 5u64, 1u16, false, 0u64))
        );
    }

    /// The hub queues no such message. The encoding is fixed all the same, so that the
    /// number of the kind is taken.
    #[test]
    fn the_reserved_mint_of_wrapped_gamma_has_its_kind() {
        let reserved = Outbound {
            bridge: 8453,
            nonce: 22,
            message: Message::MintGamma {
                netuid: NetUid::from(51),
                to: H160::repeat_byte(0xBB),
                amount: 9,
            },
        };
        assert_eq!(
            encode_message(&reserved),
            encode_arguments((
                KIND_MINT_GAMMA,
                22u64,
                51u16,
                Address(H160::repeat_byte(0xBB)),
                9u64
            ))
        );
    }

    /// A basket is named as a subnet is: the asset is 3, and the netuid field carries the
    /// basket's id. The contracts' tests decode the same bytes of the registration.
    #[test]
    fn a_basket_is_on_the_wire_as_an_asset_with_its_id() {
        let credit = Outbound {
            bridge: 8453,
            nonce: 16,
            message: Message::Credit {
                asset: SpokeAsset::Basket(7),
                to: H160::repeat_byte(0xBB),
                amount: 123_456_789,
                order: Some(4),
                refund: false,
                rate: 1_050_000_000_000_000_000,
                order_limit: 9,
                coin: 0,
            },
        };
        assert_eq!(
            encode_message(&credit),
            encode_arguments((
                KIND_CREDIT,
                16u64,
                3u8,
                7u16,
                Address(H160::repeat_byte(0xBB)),
                123_456_789u64,
                true,
                4u64,
                false,
                1_050_000_000_000_000_000u128,
                9u64
            ))
        );
        let register = Outbound {
            bridge: 8453,
            nonce: 15,
            message: Message::RegisterBasket {
                basket: 7,
                token: H160::repeat_byte(0xBE),
                name: b"Bittensor Validator Basket".to_vec().try_into().unwrap(),
                symbol: b"BETA".to_vec().try_into().unwrap(),
            },
        };
        assert_eq!(
            encode_message(&register),
            encode_arguments((
                KIND_REGISTER_BASKET,
                15u64,
                7u16,
                Address(H160::repeat_byte(0xBE)),
                UnboundedString::from("Bittensor Validator Basket"),
                UnboundedString::from("BETA"),
            ))
        );
        assert_eq!(
            hex::encode(encode_message(&register)),
            concat!(
                "0000000000000000000000000000000000000000000000000000000000000007",
                "000000000000000000000000000000000000000000000000000000000000000f",
                "0000000000000000000000000000000000000000000000000000000000000007",
                "000000000000000000000000bebebebebebebebebebebebebebebebebebebebe",
                "00000000000000000000000000000000000000000000000000000000000000c0",
                "0000000000000000000000000000000000000000000000000000000000000100",
                "000000000000000000000000000000000000000000000000000000000000001a",
                "42697474656e736f722056616c696461746f72204261736b6574000000000000",
                "0000000000000000000000000000000000000000000000000000000000000004",
                "4245544100000000000000000000000000000000000000000000000000000000",
            )
        );
        // An order that buys a basket is no order for anything else: its beneficiary
        // field is not used.
        let mut body = encode_order(&order(Destination::Basket {
            basket: 7,
            to: H160::repeat_byte(0xBB),
        }));
        body[9 * 32 + 31] = 1;
        assert_eq!(decode_order::<Account>(&body), None);
    }

    #[test]
    fn an_order_limit_is_the_abi_encoding_of_its_fields() {
        let order_limit = Outbound {
            bridge: 8453,
            nonce: 12,
            message: Message::OrderLimit { limit: u64::MAX },
        };
        assert_eq!(
            encode_message(&order_limit),
            encode_arguments((KIND_ORDER_LIMIT, 12u64, u64::MAX))
        );
    }
}
