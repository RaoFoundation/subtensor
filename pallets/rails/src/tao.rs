//! The TAO behind canonical TAO: staked on root, and the shares that divide it.
//!
//! Canonical TAO on a spoke is a share of one vault on the hub. The vault's coldkey is
//! [`rails::TAO_VAULT_ACCOUNT`] and its hotkey [`rails::TAO_HOTKEY_ACCOUNT`]. Neither has
//! a key, and neither could have one of a scheme that a quantum computer breaks: both are
//! hashes that are no Ed25519 and no Sr25519 public key. Only the hub moves the vault's
//! TAO, by running the staking code with the vault as the signer.
//!
//! The vault stakes on root at its own hotkey. The hotkey is not registered on root and
//! validates nothing. Root has no children, but root stake counts on every subnet: on each
//! subnet with an index hotkey, the hotkey lends its stake weight to the ten validators
//! that the rule of the index hotkeys picks there, and earns as a parent does. There is no
//! canonical validator.
//!
//! ```text
//! a purchase   the TAO goes to the vault and is staked, once there is the least stake
//!              that root takes; until then it waits in the vault ("idle")
//! a sale       what is idle pays first; the rest is unstaked
//! a harvest    what the stake earned is claimed and staked; then every bridge with
//!              canonical TAO is sent the vault's totals
//! ```
//!
//! ## Lazy accounting
//!
//! A share is worth what the vault holds divided by the shares of all bridges, with the
//! virtual shares of every vault of the rails ([`crate::router::VIRTUAL`]). The number of
//! shares stands still while the stake earns: the token never rebases. A spoke learns
//! what a share is worth from each payment of the hub (its `rate`) and from the totals
//! that the hub sends after a harvest ([`Message::Totals`]): the stake and the shares of
//! all bridges. No holder's balance is written.
//!
//! What a harvest brings enters the index evenly over one basket period
//! ([`Config::BasketPeriod`]), as for a basket: a buyer who comes just before a harvest
//! and leaves just after takes no part of what the earlier holders earned.

use alloc::vec::Vec;
use codec::Decode;
use frame_support::{
    ensure,
    storage::with_storage_layer,
    traits::{
        fungible::Inspect,
        tokens::{Fortitude, Preservation},
    },
    weights::Weight,
};
use sp_arithmetic::{Rounding, helpers_128bit::multiply_by_rational_with_rounding};
use sp_core::Get;
use sp_runtime::{DispatchError, DispatchResult, traits::Zero};
use subtensor_runtime_common::{
    TaoBalance, Token,
    rails::{self, BridgeId},
};

use crate::{
    Config, CurrencyOf, Error, Event, MAX_TAO_BRIDGES, Pallet, RailsStaking, SpokeAsset, TaoCap,
    TaoHarvestPeriod, TaoHarvestedAt, TaoLocked, TaoShares, TaoSupply, Tokens, WeightInfo,
    baskets::BASKET_STAKE_TOLERANCE,
    router::{alpha_for_shares, rate, shares_for_alpha},
};

impl<T: Config> Pallet<T> {
    /// The coldkey of the TAO vault ([`rails::TAO_VAULT_ACCOUNT`]).
    pub fn tao_vault() -> T::AccountId {
        Self::decode_account(&rails::TAO_VAULT_ACCOUNT)
    }

    /// The hotkey that the TAO vault stakes at on root ([`rails::TAO_HOTKEY_ACCOUNT`]).
    pub fn tao_hotkey() -> T::AccountId {
        Self::decode_account(&rails::TAO_HOTKEY_ACCOUNT)
    }

    pub(crate) fn decode_account(bytes: &[u8; 32]) -> T::AccountId {
        T::AccountId::decode(&mut &bytes[..]).unwrap_or_else(|_| Self::reserve_account())
    }

    /// What the TAO vault holds now: its stake on root, and the TAO in its account above
    /// the existential deposit.
    pub fn tao_holdings() -> (u64, u64) {
        let vault = Self::tao_vault();
        let staked = T::Staking::root_staked(&vault, &Self::tao_hotkey()).to_u64();
        let idle = CurrencyOf::<T>::balance(&vault)
            .to_u64()
            .saturating_sub(CurrencyOf::<T>::minimum_balance().to_u64());
        (staked, idle)
    }

    /// The part of the TAO vault's harvests that the shares do not divide yet. As
    /// [`Pallet::basket_locked`].
    pub fn tao_locked() -> u64 {
        let (locked, locked_at) = TaoLocked::<T>::get();
        let period = T::BasketPeriod::get().max(1);
        let left = period.saturating_sub(Self::now().saturating_sub(locked_at));
        multiply_by_rational_with_rounding(
            locked.to_u64().into(),
            left.into(),
            period.into(),
            Rounding::Up,
        )
        .and_then(|locked| u64::try_from(locked).ok())
        .unwrap_or(u64::MAX)
    }

    /// What the shares of canonical TAO divide: what the vault holds, less what it
    /// harvested and has not let in yet.
    pub fn tao_index() -> u64 {
        let (staked, idle) = Self::tao_holdings();
        staked
            .saturating_add(idle)
            .saturating_sub(Self::tao_locked())
    }

    /// The TAO that one share of canonical TAO is worth now, times
    /// [`crate::router::RATE_SCALE`].
    pub fn tao_rate() -> u128 {
        rate(Self::tao_index(), TaoShares::<T>::get())
    }

    /// Stakes what is idle in the TAO vault, if it is at least the least stake that root
    /// takes. Smaller amounts wait for the next purchase or harvest.
    fn stake_idle_tao() -> DispatchResult {
        let (_, idle) = Self::tao_holdings();
        if idle >= T::Staking::min_root_stake().to_u64() {
            T::Staking::stake_root(&Self::tao_vault(), &Self::tao_hotkey(), idle.into())?;
        }
        Ok(())
    }

    /// Opens the TAO vault's hotkey, owned by the vault. Opening it again changes nothing.
    fn open_tao_vault() -> DispatchResult {
        T::Staking::open_tao_index(&Self::tao_vault())
    }

    /// Puts `tao` from the hub account in the TAO vault and counts the shares it buys to
    /// the spoke of `bridge`. Returns the shares and the rate after.
    pub(crate) fn mint_tao(
        bridge: BridgeId,
        tao: TaoBalance,
    ) -> Result<(u64, u128), DispatchError> {
        // The portal mints its own sTAO: the registry's entry for it is only what clients
        // read, and an order needs none. A reserve of the runtime before the vault is
        // adopted first, so that no purchase can strand it.
        if TaoShares::<T>::get() == 0
            && TaoSupply::<T>::iter_values().any(|supply| !supply.is_zero())
        {
            Self::do_adopt_tao_reserve()?;
        }
        Self::open_tao_vault()?;
        let (staked, idle) = Self::tao_holdings();
        let before = staked.saturating_add(idle);
        let index = before.saturating_sub(Self::tao_locked());
        Self::transfer_tao(&Self::hub_account(), &Self::tao_vault(), tao)?;
        Self::stake_idle_tao()?;
        let (staked, idle) = Self::tao_holdings();
        let added = staked.saturating_add(idle).saturating_sub(before);
        let total = TaoShares::<T>::get();
        let shares = shares_for_alpha(added, index, total).ok_or(Error::<T>::Overflow)?;
        ensure!(shares != 0, Error::<T>::AmountTooLow);
        let total = total.checked_add(shares).ok_or(Error::<T>::Overflow)?;
        let index = index.saturating_add(added);
        let supply = TaoSupply::<T>::get(bridge)
            .to_u64()
            .checked_add(shares)
            .ok_or(Error::<T>::Overflow)?;
        // The cap is on what the bridge's shares are worth.
        let worth = alpha_for_shares(supply, index, total).ok_or(Error::<T>::Overflow)?;
        ensure!(
            worth <= TaoCap::<T>::get(bridge).to_u64(),
            Error::<T>::TaoCapExceeded
        );
        TaoShares::<T>::put(total);
        TaoSupply::<T>::insert(bridge, TaoBalance::from(supply));
        Ok((shares, rate(index, total)))
    }

    /// Takes `shares` of canonical TAO that the spoke of `bridge` burned and brings what
    /// they are worth into the hub account. What is idle pays first; the rest is unstaked.
    /// The last shares outstanding are worth all that the vault holds, the locked part
    /// of its harvests with it.
    pub(crate) fn redeem_tao(bridge: BridgeId, shares: u64) -> Result<TaoBalance, DispatchError> {
        // A reserve of the runtime before the vault is adopted first, as a purchase adopts
        // it: a sale that comes before any purchase must not find the vault empty.
        if TaoShares::<T>::get() == 0
            && TaoSupply::<T>::iter_values().any(|supply| !supply.is_zero())
        {
            Self::do_adopt_tao_reserve()?;
        }
        let supply = TaoSupply::<T>::get(bridge)
            .to_u64()
            .checked_sub(shares)
            .ok_or(Error::<T>::Unbacked)?;
        let total = TaoShares::<T>::get();
        let vault = Self::tao_vault();
        let (staked, idle) = Self::tao_holdings();
        // The last shares take all that the vault holds: what the virtual shares divide
        // and what a harvest still locks. Those who sold before left it to the shares
        // that stayed, and no later buyer earned any of it.
        let last = shares != 0 && shares == total;
        let tao = if last {
            staked.saturating_add(idle)
        } else {
            alpha_for_shares(shares, Self::tao_index(), total).ok_or(Error::<T>::Overflow)?
        };
        ensure!(tao != 0, Error::<T>::AmountTooLow);
        let needed = tao.saturating_sub(idle);
        if needed != 0 {
            // Root unstakes no less than its least stake, and an unstake that leaves less
            // than that at the hotkey takes the rest with it.
            let unstake = needed
                .max(T::Staking::min_root_stake().to_u64())
                .min(staked);
            T::Staking::unstake_root(&vault, &Self::tao_hotkey(), unstake.into())?;
        }
        let (_, idle) = Self::tao_holdings();
        let paid = tao.min(idle);
        ensure!(
            paid.saturating_add(BASKET_STAKE_TOLERANCE.mul_ceil(tao)) >= tao,
            Error::<T>::Unbacked
        );
        Self::transfer_tao(&vault, &Self::hub_account(), paid.into())?;
        if last {
            // The lock left with the last shares: the next buyer's index starts at what
            // the vault holds.
            TaoLocked::<T>::kill();
        }
        TaoShares::<T>::put(total.saturating_sub(shares));
        TaoSupply::<T>::insert(bridge, TaoBalance::from(supply));
        Ok(paid.into())
    }

    /// Claims what the TAO vault's stake earned, stakes it with what is idle, locks it
    /// for one basket period, and sends every bridge with canonical TAO the totals.
    /// Returns what the vault gained and the weight that the claim used, or why it failed
    /// and the weight used until then. A failure changes nothing.
    ///
    /// Anyone can stake at the vault's hotkey, and anyone can send a harvest. So, as at a
    /// validator of a basket's list (`claim_for_basket`), a claim that used up what the
    /// vault earned brings at least [`Config::MinHarvest`], or it fails. A vault with
    /// nothing staked earns no more: what it earned before is claimed at any size, so that
    /// it never keeps the TAO that is idle from being staked again.
    pub(crate) fn do_harvest_tao() -> Result<(TaoBalance, Weight), (DispatchError, Weight)> {
        let vault = Self::tao_vault();
        let hotkey = Self::tao_hotkey();
        let (staked, idle) = Self::tao_holdings();
        let before = staked.saturating_add(idle);
        let mut used = Weight::zero();
        with_storage_layer(|| {
            let claim = match T::Staking::claim_root(&vault, &hotkey) {
                Ok(claim) => claim,
                Err((error, weight)) => {
                    used = weight;
                    return Err(error);
                }
            };
            used = claim.weight;
            let (staked_now, idle) = Self::tao_holdings();
            let earned = staked_now.saturating_add(idle).saturating_sub(before);
            let nothing_happened = earned == 0 && !claim.used_up;
            ensure!(
                staked == 0 || nothing_happened || earned >= T::MinHarvest::get().to_u64(),
                Error::<T>::HarvestTooSmall
            );
            Self::stake_idle_tao()
        })
        .map_err(|error| (error, used))?;
        let (staked, idle) = Self::tao_holdings();
        let earned = staked.saturating_add(idle).saturating_sub(before);
        if earned != 0 {
            let (locked, started) =
                Self::merged_lock(Self::tao_locked(), TaoLocked::<T>::get().1, earned);
            TaoLocked::<T>::put((TaoBalance::from(locked), started));
        }
        TaoHarvestedAt::<T>::put(Self::now());
        Self::report_tao_totals();
        Self::deposit_event(Event::TaoHarvested { tao: earned.into() });
        Ok((earned.into(), used))
    }

    /// Queues the TAO vault's totals to every bridge that has canonical TAO and is
    /// started. A bridge whose queue is full misses them; the next totals or the next
    /// payment tell it the rate.
    pub(crate) fn report_tao_totals() {
        let entry = crate::TotalsEntry {
            asset: SpokeAsset::Tao,
            stake: u128::from(Self::tao_index()),
            shares: u128::from(TaoShares::<T>::get()),
        };
        let bridges: Vec<BridgeId> = Tokens::<T>::iter_keys()
            .filter(|(_, asset)| *asset == SpokeAsset::Tao)
            .map(|(bridge, _)| bridge)
            .take(MAX_TAO_BRIDGES as usize)
            .collect();
        Self::send_totals(&bridges, &[entry], Self::now());
    }

    /// Harvests the TAO vault on idle, once in [`TaoHarvestPeriod`] blocks, if the block
    /// has room for it. A period of zero harvests only by the call.
    pub(crate) fn harvest_tao_on_idle(remaining: Weight) -> Weight {
        let period = TaoHarvestPeriod::<T>::get();
        let check = T::DbWeight::get().reads(2);
        if period == 0 || Self::now().saturating_sub(TaoHarvestedAt::<T>::get()) < period {
            return check;
        }
        let needed = Self::harvest_tao_weight();
        if remaining.any_lt(needed.saturating_add(check)) {
            return check;
        }
        // A harvest that fails part way leaves nothing behind.
        let harvest = frame_support::storage::with_transaction(|| {
            let harvest = Self::do_harvest_tao();
            if harvest.is_ok() {
                sp_runtime::TransactionOutcome::Commit(Ok(harvest))
            } else {
                sp_runtime::TransactionOutcome::Rollback(Ok(harvest))
            }
        })
        .unwrap_or_else(|error: DispatchError| Err((error, Weight::zero())));
        match harvest {
            Ok(_) => needed.saturating_add(check),
            Err((_, used)) => {
                // Try again in a period: a claim that fails keeps failing for a while, and
                // one that is too small needs time to grow.
                TaoHarvestedAt::<T>::put(Self::now());
                used.saturating_add(check)
                    .saturating_add(T::DbWeight::get().writes(1))
            }
        }
    }

    /// At least the weight of a harvest of the TAO vault: the claim, staking what is
    /// idle, and a message to each bridge.
    pub fn harvest_tao_weight() -> Weight {
        let bridges = u64::from(MAX_TAO_BRIDGES);
        <T as Config>::WeightInfo::harvest_basket()
            .saturating_add(T::Staking::claim_root_weight(&Self::tao_hotkey()))
            .saturating_add(<T as Config>::WeightInfo::send_bridge_limits().saturating_mul(bridges))
            .saturating_add(T::DbWeight::get().reads_writes(bridges.saturating_add(4), 3))
    }

    /// Moves the TAO of the old reserve into the TAO vault and stakes it. Each bridge's
    /// canonical TAO was one TAO each: its shares are what it had, one for one. Once.
    pub(crate) fn do_adopt_tao_reserve() -> DispatchResult {
        ensure!(TaoShares::<T>::get() == 0, Error::<T>::TaoReserveAdopted);
        Self::open_tao_vault()?;
        let reserve = Self::reserve_account();
        let held = CurrencyOf::<T>::reducible_balance(
            &reserve,
            Preservation::Expendable,
            Fortitude::Polite,
        );
        if !held.is_zero() {
            Self::transfer_tao(&reserve, &Self::tao_vault(), held)?;
        }
        let shares = TaoSupply::<T>::iter_values()
            .fold(0u64, |sum, supply| sum.saturating_add(supply.to_u64()));
        TaoShares::<T>::put(shares);
        Self::stake_idle_tao()?;
        Self::deposit_event(Event::TaoReserveAdopted { tao: held, shares });
        Ok(())
    }
}
