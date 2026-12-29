//! The baskets of root validators, opened and listed by the hub itself.
//!
//! On Bittensor every validator registered on root has a basket: the fund of subnet alpha
//! that its root dividends build, of which each account that stakes TAO at it owns a part.
//! The rails give each such basket a token on the spokes. The hub walks root's uids on
//! idle and, for each validator:
//!
//! - opens its basket if it has none: TAO staked at that validator alone, under the name
//!   and symbol of the validator's on-chain identity, prefixed with `beta`
//!   ([`Pallet::basket_identity`]). The admin can keep a validator out
//!   ([`BasketBlocklist`]);
//! - follows it to a new hotkey: a validator that swaps its hotkey keeps its uid on root,
//!   and the staking pallet moves the basket's stake to the new hotkey. The hub sees the
//!   new hotkey at the uid of the old one with the basket's stake at it, and the basket
//!   continues there;
//! - lists the basket on each started bridge whose portal's basket token code it knows
//!   ([`BasketTokenCode`]).
//!
//! A basket takes purchases while its validator is on root and not on the blocklist. A
//! validator that leaves root leaves its basket to sales: its holders sell what it has.
//! If the validator comes back, so do purchases. A basket that the admin opened at several
//! validators, before the hub opened them by itself, takes sales only.
//!
//! The token's name and symbol are those of the opening: the portal renames only alpha
//! tokens.

use alloc::{string::ToString, vec, vec::Vec};
use frame_support::{BoundedVec, ensure, storage::with_storage_layer, weights::Weight};
use sp_core::{Get, H160};
use sp_runtime::{DispatchResult, Permill};
use subtensor_runtime_common::{
    TaoBalance, Token,
    rails::{BasketId, BridgeId},
};

use crate::{
    Basket, BasketBlocklist, BasketRules, BasketRulesOf, BasketSymbols, BasketTokenCode,
    BasketWalk, Baskets, Config, Constituent, Error, Event, Message, NextBasketId, Pallet,
    RailsStaking, RootUidBaskets, SpokeAsset, TokenInfo, TokenName, TokenSymbol, Tokens,
    ValidatorBaskets, WeightInfo,
};

/// The most uids of root that the walk looks at in one block.
pub const UIDS_PER_BLOCK: usize = 4;

/// What every symbol of a validator's basket starts with: the basket of a root validator
/// is its "beta".
pub const BASKET_SYMBOL_PREFIX: &[u8] = b"beta";

/// The longest symbol of a validator's basket. A deployment can put a letter before it
/// (the test deployments put `s`), and wallets show symbols of up to 11.
pub const BASKET_SYMBOL_LENGTH: usize = 10;

/// How many numbers the hub tries for a new basket whose account is in use.
const OPEN_TRIES: u16 = 8;

impl<T: Config> Pallet<T> {
    /// Whether `basket` takes purchases: it is the basket that the hub opened for its
    /// validator ([`ValidatorBaskets`]), and that validator is on root and not on the
    /// blocklist. The hub opens each such basket with its validator alone; a basket that
    /// the admin opened at several validators before is no validator's and takes sales
    /// only.
    pub fn basket_takes_purchases(basket: BasketId, record: &Basket<T::AccountId>) -> bool {
        let Some(constituent) = record.validators.first() else {
            return false;
        };
        let validator = &constituent.validator;
        ValidatorBaskets::<T>::get(validator) == Some(basket)
            && T::Staking::is_root_validator(validator)
            && !BasketBlocklist::<T>::contains_key(validator)
    }

    /// Opens `basket` at `validators`, with a token of `name` and `symbol`, holding at most
    /// `cap`. The walk opens each validator's basket so; tests open others.
    pub fn do_open_basket(
        basket: BasketId,
        name: TokenName,
        symbol: TokenSymbol,
        cap: TaoBalance,
        validators: crate::Constituents<T::AccountId>,
    ) -> DispatchResult {
        ensure!(
            !Baskets::<T>::contains_key(basket),
            Error::<T>::BasketExists
        );
        Self::ensure_well_formed_weights(&validators)?;
        ensure!(
            validators
                .iter()
                .all(|constituent| T::Staking::is_root_validator(&constituent.validator)),
            Error::<T>::NotARootValidator
        );
        // Someone can have sent stake to this account before the runtime protected the
        // hub's accounts. Each sale would read it for ever: the basket takes another
        // number.
        ensure!(
            T::Staking::is_unused(&Self::basket_account(basket)),
            Error::<T>::BasketAccountInUse
        );
        let validator = validators
            .first()
            .map(|constituent| constituent.validator.clone())
            .ok_or(Error::<T>::InvalidBasketWeights)?;
        let now = Self::now();
        Baskets::<T>::insert(
            basket,
            Basket {
                name,
                symbol: symbol.clone(),
                shares: 0,
                cap,
                validators,
                rebalanced_at: now,
                locked: TaoBalance::ZERO,
                locked_at: now,
                booked: TaoBalance::ZERO,
            },
        );
        BasketSymbols::<T>::insert(symbol, basket);
        Self::deposit_event(Event::BasketOpened {
            basket,
            validator,
            cap,
        });
        Ok(())
    }

    /// Opens the basket of the root validator `validator` under the next free number.
    /// Returns its number, or `None` if no number was free.
    pub(crate) fn open_validator_basket(
        validator: &T::AccountId,
        rules: &BasketRules,
    ) -> Option<BasketId> {
        let mut basket = NextBasketId::<T>::get().max(1);
        for _ in 0..OPEN_TRIES {
            let (name, symbol) = Self::basket_identity(validator, basket);
            let validators = BoundedVec::truncate_from(vec![Constituent {
                validator: validator.clone(),
                weight: Permill::one(),
                max_share: Permill::one(),
                max_stake: TaoBalance::from(u64::MAX),
            }]);
            let next = basket.checked_add(1)?;
            match Self::do_open_basket(basket, name, symbol, rules.cap, validators) {
                Ok(()) => {
                    ValidatorBaskets::<T>::insert(validator, basket);
                    NextBasketId::<T>::put(next);
                    return Some(basket);
                }
                // A number whose account someone sent stake to is never free: the next
                // basket starts after it, so that a few such gifts cannot hold every
                // basket back.
                Err(error) if error == Error::<T>::BasketAccountInUse.into() => {
                    NextBasketId::<T>::put(next);
                }
                Err(_) => {}
            }
            basket = next;
        }
        None
    }

    /// The name and the symbol of the token of `validator`'s basket, if it opens under
    /// the number `basket`. The name is `beta` and the name in the validator's on-chain
    /// identity, or its hotkey without one. The symbol is `beta` and the letters and
    /// digits of that name, in capitals, as many as fit; a symbol that another basket has
    /// takes the basket's number in its place.
    pub fn basket_identity(validator: &T::AccountId, basket: BasketId) -> (TokenName, TokenSymbol) {
        let identity = T::Staking::identity_name(validator).filter(|name| !name.is_empty());
        let label = identity
            .clone()
            .unwrap_or_else(|| Self::hotkey_label(validator));
        let mut name = BASKET_SYMBOL_PREFIX.to_vec();
        name.push(b' ');
        name.extend(label);
        let mut letters: Vec<u8> = identity
            .unwrap_or_else(|| Self::hotkey_label(validator))
            .into_iter()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_uppercase())
            .collect();
        // The `0X` of a hotkey says nothing.
        if letters.starts_with(b"0X") {
            letters.drain(..2);
        }
        let room = BASKET_SYMBOL_LENGTH.saturating_sub(BASKET_SYMBOL_PREFIX.len());
        let with = |tail: &[u8]| -> TokenSymbol {
            let mut symbol = BASKET_SYMBOL_PREFIX.to_vec();
            symbol.extend(tail.iter().take(room));
            TokenSymbol::truncate_from(symbol)
        };
        let symbol = with(&letters);
        let taken = BasketSymbols::<T>::get(&symbol).is_some_and(|other| other != basket);
        let symbol = if letters.is_empty() || taken {
            with(basket.to_string().as_bytes())
        } else {
            symbol
        };
        (TokenName::truncate_from(name), symbol)
    }

    /// `0x` and the first and last bytes of the hotkey's encoding, in hex.
    fn hotkey_label(validator: &T::AccountId) -> Vec<u8> {
        use codec::Encode;
        let bytes = validator.encode();
        let hex = |part: &[u8]| -> Vec<u8> {
            part.iter()
                .flat_map(|byte| {
                    let digit = |nibble: u8| b"0123456789abcdef".get(usize::from(nibble)).copied();
                    [digit(byte >> 4), digit(byte & 0x0f)]
                })
                .flatten()
                .collect()
        };
        let mut label = b"0x".to_vec();
        label.extend(hex(bytes.get(..3).unwrap_or_default()));
        label.extend("…".as_bytes());
        label.extend(hex(bytes
            .get(bytes.len().saturating_sub(3)..)
            .unwrap_or_default()));
        label
    }

    /// Where the portal of `bridge` creates the token of `basket`: the minimal proxy
    /// (EIP-1167) of the bridge's basket token code ([`BasketTokenCode`]), created by the
    /// portal with CREATE2 and the basket's number as salt. None while the admin has not
    /// set the code.
    pub fn basket_token_address(bridge: BridgeId, basket: BasketId) -> Option<H160> {
        let code = BasketTokenCode::<T>::get(bridge)?;
        let portal = pallet_tusd::Bridges::<T>::get(bridge)?.route.portal;
        // The proxy's creation code: 55 bytes around the code's address.
        let mut creation = Vec::with_capacity(55);
        creation.extend([
            0x3d, 0x60, 0x2d, 0x80, 0x60, 0x0a, 0x3d, 0x39, 0x81, 0xf3, 0x36, 0x3d, 0x3d, 0x37,
            0x3d, 0x3d, 0x3d, 0x36, 0x3d, 0x73,
        ]);
        creation.extend(code.as_bytes());
        creation.extend([
            0x5a, 0xf4, 0x3d, 0x82, 0x80, 0x3e, 0x90, 0x3d, 0x91, 0x60, 0x2b, 0x57, 0xfd, 0x5b,
            0xf3,
        ]);
        let hash = sp_io::hashing::keccak_256(&creation);
        // 0xff, the portal's 20 bytes, the salt (the basket as a word), the code's hash.
        let mut preimage = Vec::with_capacity(85);
        preimage.push(0xff);
        preimage.extend(portal.as_bytes().iter().skip(12));
        preimage.extend([0u8; 30]);
        preimage.extend(basket.to_be_bytes());
        preimage.extend(hash);
        let hash = sp_io::hashing::keccak_256(&preimage);
        let mut address = H160::zero();
        for (byte, from) in address.as_bytes_mut().iter_mut().zip(hash.iter().skip(12)) {
            *byte = *from;
        }
        Some(address)
    }

    /// Lists the token of `basket` on the spoke of `bridge` at `address`, and queues its
    /// creation and the basket's composition to the portal.
    pub fn do_list_basket(basket: BasketId, bridge: BridgeId, address: H160) -> DispatchResult {
        let record = Baskets::<T>::get(basket).ok_or(Error::<T>::BasketUnknown)?;
        Self::ensure_bridge_enabled(bridge)?;
        let asset = SpokeAsset::Basket(basket);
        ensure!(
            !Tokens::<T>::contains_key(bridge, asset),
            Error::<T>::BasketExists
        );
        let token = TokenInfo {
            address,
            name: record.name.clone(),
            symbol: record.symbol.clone(),
        };
        Tokens::<T>::insert(bridge, asset, token.clone());
        Self::enqueue(
            bridge,
            Message::RegisterBasket {
                basket,
                token: address,
                name: record.name,
                symbol: record.symbol,
            },
        )?;
        Self::send_basket_composition(basket, &[bridge]);
        Self::deposit_event(Event::TokenRegistered {
            bridge,
            asset,
            token,
        });
        Ok(())
    }

    /// The swap of a hotkey moved the root stake of the account `account` from `old` to
    /// `new`. If `account` is the account of a basket, the basket follows the hotkey at
    /// once: its list of validators, the basket of the validator, and the blocklist. The
    /// spokes learn the new composition. The walk of root's uids only follows a swap
    /// later, if at all: a basket whose stake moved under it would take no order until
    /// then (`BasketImpaired`), and a blocked validator would leave the blocklist with a
    /// new hotkey.
    pub fn on_root_hotkey_swap(account: &T::AccountId, old: &T::AccountId, new: &T::AccountId) {
        Self::on_root_slot_swap(old, new);
        let Some(basket) = Self::basket_of_account(account) else {
            return;
        };
        let Some(mut record) = Baskets::<T>::get(basket) else {
            return;
        };
        let Some(from) = record.validators.iter().position(|c| &c.validator == old) else {
            return;
        };
        if let Some(to) = record.validators.iter().position(|c| &c.validator == new) {
            // The basket already has the new hotkey: the swap merged the two stakes into
            // one, so the two places merge too, or the stake would count twice.
            let gone = record.validators.remove(from);
            let to = if from < to { to.saturating_sub(1) } else { to };
            if let Some(kept) = record.validators.get_mut(to) {
                kept.weight =
                    sp_runtime::traits::Saturating::saturating_add(kept.weight, gone.weight);
                kept.max_share =
                    sp_runtime::traits::Saturating::saturating_add(kept.max_share, gone.max_share);
                kept.max_stake = kept.max_stake.saturating_add(gone.max_stake);
            }
        } else if let Some(constituent) = record.validators.get_mut(from) {
            constituent.validator = new.clone();
        }
        Baskets::<T>::insert(basket, record);
        if ValidatorBaskets::<T>::get(old) == Some(basket) {
            ValidatorBaskets::<T>::remove(old);
            // A hotkey that has a basket of its own keeps it: the basket that followed
            // the swap is impaired, not the other one orphaned.
            if !ValidatorBaskets::<T>::contains_key(new) {
                ValidatorBaskets::<T>::insert(new, basket);
            }
        }
        let bridges: Vec<BridgeId> = crate::ChainPortals::<T>::iter_values().flatten().collect();
        Self::send_basket_composition(basket, &bridges);
        Self::deposit_event(Event::BasketFollowedHotkey {
            basket,
            from: old.clone(),
            to: new.clone(),
        });
    }

    /// The root slot of `old` moved to `new`: a blocked validator stays blocked under its
    /// new hotkey, with a basket or not, and whether its stake moved or stayed.
    pub fn on_root_slot_swap(old: &T::AccountId, new: &T::AccountId) {
        if BasketBlocklist::<T>::take(old).is_some() {
            BasketBlocklist::<T>::insert(new, ());
        }
    }

    /// The basket whose account `account` is, if it is one.
    pub fn basket_of_account(account: &T::AccountId) -> Option<BasketId> {
        use sp_runtime::traits::AccountIdConversion;
        match frame_support::PalletId::try_from_sub_account::<([u8; 4], BasketId)>(account) {
            Some((pallet, (tag, basket)))
                if pallet == <T as Config>::PalletId::get()
                    && tag == subtensor_runtime_common::rails::BASKET_ACCOUNT_TAG =>
            {
                Some(basket)
            }
            _ => None,
        }
    }

    /// The basket that the hotkey `validator` continues, at `uid` of root: the basket of
    /// the validator that held the uid before, if that validator left root, its basket
    /// has stake at `validator` and it is the basket of that validator alone. That is a
    /// swap of the hotkey: the basket follows it, and the hub tells the spokes.
    pub(crate) fn follow_hotkey(uid: u16, validator: &T::AccountId) -> Option<BasketId> {
        let basket = RootUidBaskets::<T>::get(uid)?;
        let mut record = Baskets::<T>::get(basket)?;
        if record.validators.len() != 1 {
            return None;
        }
        let constituent = record.validators.get_mut(0)?;
        let from = constituent.validator.clone();
        if &from == validator
            || T::Staking::is_root_validator(&from)
            || ValidatorBaskets::<T>::get(&from) != Some(basket)
            // A hotkey that has a basket of its own keeps it.
            || ValidatorBaskets::<T>::contains_key(validator)
            || T::Staking::root_staked(&Self::basket_account(basket), validator).to_u64() == 0
        {
            return None;
        }
        constituent.validator = validator.clone();
        Baskets::<T>::insert(basket, record);
        ValidatorBaskets::<T>::remove(&from);
        ValidatorBaskets::<T>::insert(validator, basket);
        let bridges: Vec<BridgeId> = crate::ChainPortals::<T>::iter_values().flatten().collect();
        Self::send_basket_composition(basket, &bridges);
        Self::deposit_event(Event::BasketFollowedHotkey {
            basket,
            from,
            to: validator.clone(),
        });
        Some(basket)
    }

    /// What looking at one uid can cost at most, besides opening a basket and the
    /// messages it queues: the reads of the validator's basket, of the uid's basket and
    /// its validator, the blocklist, the stake, and for each bridge its token, its queue
    /// and its code.
    fn basket_look_weight(bridges: u32) -> Weight {
        T::DbWeight::get()
            .reads(12u64.saturating_add(u64::from(bridges).saturating_mul(5)))
            .saturating_add(T::DbWeight::get().writes(4))
    }

    /// Looks at the next uids of root, as far as `remaining` allows: follows validators to
    /// their new hotkeys, opens the baskets of validators that have none, and lists the
    /// baskets that take purchases on the started bridges that lack them. Returns the
    /// weight used.
    pub fn walk_baskets(remaining: Weight) -> Weight {
        let db = T::DbWeight::get();
        // Room for the rules, the bridges and root's validators, before any of them is read.
        let mut used = db.reads(3);
        if remaining.any_lt(used.saturating_add(T::Staking::root_validators_weight())) {
            return Weight::zero();
        }
        let rules = BasketRulesOf::<T>::get();
        if !rules.automatic {
            return db.reads(1);
        }
        let bridges = Self::listing_bridges();
        let count = u32::try_from(bridges.len()).unwrap_or(u32::MAX);
        used = used.saturating_add(db.reads(u64::from(count)));
        // What it read of the bridges is spent, whether or not root's validators fit.
        if remaining.any_lt(used.saturating_add(T::Staking::root_validators_weight())) {
            return used;
        }
        used = used.saturating_add(T::Staking::root_validators_weight());
        let mut validators = T::Staking::root_validators();
        validators.sort_by_key(|(uid, _)| *uid);
        let look = Self::basket_look_weight(count);
        let open = <T as Config>::WeightInfo::open_basket();
        let list_weight = <T as Config>::WeightInfo::list_basket();
        let mut at = usize::from(BasketWalk::<T>::get());
        let mut messages = rules.per_block;
        for _ in 0..UIDS_PER_BLOCK.min(validators.len()) {
            let worst = look.saturating_add(open).saturating_add(
                list_weight.saturating_mul(u64::from(rules.per_block.min(count.saturating_add(1)))),
            );
            if remaining.any_lt(used.saturating_add(worst)) {
                break;
            }
            if at >= validators.len() {
                at = 0;
            }
            let Some((uid, validator)) = validators.get(at) else {
                break;
            };
            used = used.saturating_add(look);
            let basket = ValidatorBaskets::<T>::get(validator)
                .or_else(|| Self::follow_hotkey(*uid, validator))
                .or_else(|| {
                    if BasketBlocklist::<T>::contains_key(validator) {
                        return None;
                    }
                    used = used.saturating_add(open);
                    Self::open_validator_basket(validator, &rules)
                });
            let mut unfinished = false;
            if let Some(basket) = basket {
                RootUidBaskets::<T>::insert(uid, basket);
                let open_for_purchases = Baskets::<T>::get(basket)
                    .is_some_and(|record| Self::basket_takes_purchases(basket, &record));
                for bridge in bridges.iter().copied() {
                    if !open_for_purchases
                        || !Self::has_room(bridge)
                        || Tokens::<T>::contains_key(bridge, SpokeAsset::Basket(basket))
                    {
                        continue;
                    }
                    let Some(address) = Self::basket_token_address(bridge, basket) else {
                        continue;
                    };
                    if messages == 0 {
                        unfinished = true;
                        break;
                    }
                    if with_storage_layer(|| Self::do_list_basket(basket, bridge, address)).is_ok()
                    {
                        used = used.saturating_add(list_weight);
                        messages = messages.saturating_sub(1);
                    }
                }
            }
            if unfinished {
                break;
            }
            at = at.saturating_add(1);
        }
        BasketWalk::<T>::put(u16::try_from(at).unwrap_or_default());
        used.saturating_add(db.writes(1))
    }
}
