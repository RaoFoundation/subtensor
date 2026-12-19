#![cfg_attr(not(feature = "std"), no_std)]

// FRAME
use frame_support::{
    pallet_prelude::*,
    storage::{TransactionOutcome, with_transaction},
    traits::{
        Imbalance, IsSubType, OnUnbalanced,
        fungible::{
            Balanced, Credit, Debt, DecreaseIssuance, Imbalance as FungibleImbalance,
            IncreaseIssuance, Inspect,
        },
        tokens::{Precision, WithdrawConsequence},
    },
    weights::{WeightToFeeCoefficient, WeightToFeeCoefficients, WeightToFeePolynomial},
};
use pallet_evm::{
    AddressMapping, BalanceConverter, Config as EvmConfig, EvmBalance, OnChargeEVMTransaction,
};

// Runtime
use sp_runtime::{
    DispatchError, FixedPointNumber, Perbill, Perquintill, Saturating,
    traits::{Convert, DispatchInfoOf, PostDispatchInfoOf},
    transaction_validity::{InvalidTransaction, TransactionValidityError},
};

// Pallets
use pallet_subtensor::Call as SubtensorCall;
use pallet_transaction_payment::Config as PTPConfig;
use pallet_transaction_payment::{Multiplier, MultiplierUpdate, OnChargeTransaction};
use subtensor_swap_interface::SwapHandler;

// Misc
use core::marker::PhantomData;
use smallvec::smallvec;
use sp_core::H160;
use sp_runtime::traits::SaturatedConversion;
use sp_std::vec::Vec;
use subtensor_runtime_common::{AlphaBalance, AuthorshipInfo, NetUid, TaoBalance};

// Tests
#[cfg(test)]
mod tests;

type AccountIdOf<T> = <T as frame_system::Config>::AccountId;
type CallOf<T> = <T as frame_system::Config>::RuntimeCall;

/// Rao charged per unit of declared `ref_time`, as a fraction. 0.00025 rao per
/// picosecond; spec 467 halved this from 0.0005.
pub const WEIGHT_FEE_PER_REF_TIME: Perbill = Perbill::from_parts(250_000);

/// Rao charged per encoded byte of the extrinsic, as a fraction. Half a rao per
/// byte; spec 467 halved this from `IdentityFee` (one rao per byte).
pub const LENGTH_FEE_PER_BYTE: Perbill = Perbill::from_parts(500_000_000);

fn linear_polynomial(coeff_frac: Perbill) -> WeightToFeeCoefficients<TaoBalance> {
    let coefficient: WeightToFeeCoefficient<TaoBalance> = WeightToFeeCoefficient {
        coeff_integer: TaoBalance::new(0),
        coeff_frac,
        negative: false,
        degree: 1,
    };

    smallvec![coefficient] as WeightToFeeCoefficients<TaoBalance>
}

/// No dispatchable pallet: AdminUtils writes these parameters after root authorization.
#[allow(clippy::expect_used)] // FRAME-generated storage and metadata code.
#[frame_support::pallet]
pub mod transaction_fee_parameters {
    use frame_support::pallet_prelude::*;
    use sp_runtime::{FixedU128, Perbill};

    #[pallet::pallet]
    #[pallet::without_storage_info]
    pub struct Pallet<T>(_);
    #[pallet::config]
    pub trait Config: frame_system::Config {}

    #[pallet::type_value]
    pub fn DefaultWeightFee() -> Perbill {
        super::WEIGHT_FEE_PER_REF_TIME
    }
    #[pallet::storage]
    pub type WeightFeePerRefTime<T: Config> =
        StorageValue<_, Perbill, ValueQuery, DefaultWeightFee>;
    #[pallet::type_value]
    pub fn DefaultLengthFee() -> Perbill {
        super::LENGTH_FEE_PER_BYTE
    }
    #[pallet::storage]
    pub type LengthFeePerByte<T: Config> = StorageValue<_, Perbill, ValueQuery, DefaultLengthFee>;
    #[pallet::type_value]
    pub fn DefaultOperationalMultiplier() -> u8 {
        5
    }
    #[pallet::storage]
    pub type OperationalFeeMultiplier<T: Config> =
        StorageValue<_, u8, ValueQuery, DefaultOperationalMultiplier>;
    #[pallet::type_value]
    pub fn DefaultMinimumMultiplier() -> FixedU128 {
        FixedU128::from_u32(1)
    }
    #[pallet::storage]
    pub type MinimumFeeMultiplier<T: Config> =
        StorageValue<_, FixedU128, ValueQuery, DefaultMinimumMultiplier>;

    #[pallet::type_value]
    pub fn DefaultColdkeySwapCost() -> subtensor_runtime_common::TaoBalance {
        subtensor_runtime_common::TaoBalance::new(100_000_000)
    }
    #[pallet::storage]
    pub type ColdkeySwapCost<T: Config> =
        StorageValue<_, subtensor_runtime_common::TaoBalance, ValueQuery, DefaultColdkeySwapCost>;
    #[pallet::type_value]
    pub fn DefaultHotkeySwapCost() -> subtensor_runtime_common::TaoBalance {
        subtensor_runtime_common::TaoBalance::new(1_000_000)
    }
    #[pallet::storage]
    pub type HotkeySwapCost<T: Config> =
        StorageValue<_, subtensor_runtime_common::TaoBalance, ValueQuery, DefaultHotkeySwapCost>;
}

pub struct RuntimeColdkeySwapCost<T>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> frame_support::traits::Get<TaoBalance>
    for RuntimeColdkeySwapCost<T>
{
    fn get() -> TaoBalance {
        transaction_fee_parameters::ColdkeySwapCost::<T>::get()
    }
}

pub struct RuntimeHotkeySwapCost<T>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> frame_support::traits::Get<TaoBalance>
    for RuntimeHotkeySwapCost<T>
{
    fn get() -> TaoBalance {
        transaction_fee_parameters::HotkeySwapCost::<T>::get()
    }
}

pub struct StorageFeeMultiplier<T>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> pallet_transaction_payment::MultiplierUpdate
    for StorageFeeMultiplier<T>
{
    fn min() -> pallet_transaction_payment::Multiplier {
        transaction_fee_parameters::MinimumFeeMultiplier::<T>::get()
    }
    fn max() -> pallet_transaction_payment::Multiplier {
        Self::min()
    }
    fn target() -> sp_runtime::Perquintill {
        Default::default()
    }
    fn variability() -> pallet_transaction_payment::Multiplier {
        Default::default()
    }
}
impl<T: transaction_fee_parameters::Config>
    sp_runtime::traits::Convert<
        pallet_transaction_payment::Multiplier,
        pallet_transaction_payment::Multiplier,
    > for StorageFeeMultiplier<T>
{
    fn convert(
        previous: pallet_transaction_payment::Multiplier,
    ) -> pallet_transaction_payment::Multiplier {
        let current = <Self as pallet_transaction_payment::MultiplierUpdate>::min();
        // Immediate effect in both directions; this runtime has no congestion adjustment.
        let _ = previous;
        current
    }
}

pub struct RuntimeMinimumFeeMultiplier<T>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> frame_support::traits::Get<Multiplier>
    for RuntimeMinimumFeeMultiplier<T>
{
    fn get() -> Multiplier {
        transaction_fee_parameters::MinimumFeeMultiplier::<T>::get()
    }
}

/// Congestion adjustment with a root-controlled storage floor.
///
/// `TargetedFeeAdjustment` rounds a zero multiplier's upward adjustment back
/// to zero. Ensure above-target traffic makes the smallest representable
/// increase in that case, so a root-selected zero floor does not trap fees
/// there permanently.
pub struct RuntimeFeeMultiplier<T, S, V, X>(PhantomData<(T, S, V, X)>);

type BaseFeeMultiplier<T, S, V, X> =
    pallet_transaction_payment::TargetedFeeAdjustment<T, S, V, RuntimeMinimumFeeMultiplier<T>, X>;

impl<T, S, V, X> MultiplierUpdate for RuntimeFeeMultiplier<T, S, V, X>
where
    T: frame_system::Config + transaction_fee_parameters::Config,
    S: Get<Perquintill>,
    V: Get<Multiplier>,
    X: Get<Multiplier>,
{
    fn min() -> Multiplier {
        // FRAME's integrity check requires a recoverable lower bound even for
        // a deliberately fixed multiplier (the release default is 1.0). The
        // actual update floor remains the root-controlled storage value below.
        X::get().min(Multiplier::saturating_from_rational(1, 5))
    }

    fn max() -> Multiplier {
        X::get()
    }

    fn target() -> Perquintill {
        S::get()
    }

    fn variability() -> Multiplier {
        V::get()
    }
}

impl<T, S, V, X> Convert<Multiplier, Multiplier> for RuntimeFeeMultiplier<T, S, V, X>
where
    T: frame_system::Config + transaction_fee_parameters::Config,
    S: Get<Perquintill>,
    V: Get<Multiplier>,
    X: Get<Multiplier>,
{
    fn convert(previous: Multiplier) -> Multiplier {
        let next = BaseFeeMultiplier::<T, S, V, X>::convert(previous);
        let min = transaction_fee_parameters::MinimumFeeMultiplier::<T>::get();
        let previous = previous.max(min);
        if next == previous && above_target_weight::<T, S>() {
            previous
                .saturating_add(Multiplier::from_inner(1))
                .clamp(min, Self::max())
        } else {
            next
        }
    }
}

fn above_target_weight<T: frame_system::Config, S: Get<Perquintill>>() -> bool {
    let weights = T::BlockWeights::get();
    let normal_max = weights
        .get(DispatchClass::Normal)
        .max_total
        .unwrap_or(weights.max_block);
    let normal = frame_system::Pallet::<T>::block_weight()
        .get(DispatchClass::Normal)
        .min(normal_max);
    let ref_time = Perbill::from_rational(normal.ref_time(), normal_max.ref_time().max(1));
    let proof_size = Perbill::from_rational(normal.proof_size(), normal_max.proof_size().max(1));
    if ref_time >= proof_size {
        u128::from(normal.ref_time()) > u128::from(S::get().mul_floor(normal_max.ref_time()))
    } else {
        u128::from(normal.proof_size()) > u128::from(S::get().mul_floor(normal_max.proof_size()))
    }
}

pub struct RuntimeOperationalFeeMultiplier<T>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> frame_support::traits::Get<u8>
    for RuntimeOperationalFeeMultiplier<T>
{
    fn get() -> u8 {
        // `pallet_transaction_payment` publishes this Config type as a metadata
        // constant. Native metadata has no externalities; when present, read directly
        // through them instead of nesting a runtime-interface storage call.
        #[cfg(feature = "std")]
        {
            use codec::Decode;

            sp_externalities::with_externalities(|ext| {
                ext.storage(
                    &transaction_fee_parameters::OperationalFeeMultiplier::<T>::hashed_key(),
                )
            })
            .flatten()
            .and_then(|bytes| u8::decode(&mut &bytes[..]).ok())
            .unwrap_or(5)
        }
        #[cfg(not(feature = "std"))]
        {
            transaction_fee_parameters::OperationalFeeMultiplier::<T>::get()
        }
    }
}

pub struct LinearWeightToFee<T = ()>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> WeightToFeePolynomial for LinearWeightToFee<T> {
    type Balance = TaoBalance;

    fn polynomial() -> WeightToFeeCoefficients<Self::Balance> {
        linear_polynomial(transaction_fee_parameters::WeightFeePerRefTime::<T>::get())
    }
}

pub struct LinearLengthToFee<T = ()>(PhantomData<T>);
impl<T: transaction_fee_parameters::Config> WeightToFeePolynomial for LinearLengthToFee<T> {
    type Balance = TaoBalance;

    fn polynomial() -> WeightToFeeCoefficients<Self::Balance> {
        linear_polynomial(transaction_fee_parameters::LengthFeePerByte::<T>::get())
    }
}

/// Trait that allows working with Alpha
pub trait AlphaFeeHandler<T: frame_system::Config> {
    fn can_withdraw_in_alpha(
        coldkey: &AccountIdOf<T>,
        alpha_vec: &[(AccountIdOf<T>, NetUid)],
        tao_amount: TaoBalance,
    ) -> bool;
    fn withdraw_in_alpha(
        coldkey: &AccountIdOf<T>,
        alpha_vec: &[(AccountIdOf<T>, NetUid)],
        tao_amount: TaoBalance,
    ) -> Result<(AlphaBalance, TaoBalance, NetUid), TransactionValidityError>;
    /// Give `tao_amount` of an alpha-paid fee back to `coldkey`, in TAO: the TAO the fee
    /// sale left on the `netuid` subnet account moves to the payer's free balance, the same
    /// refund a TAO payer gets. Returns what was refunded, or `None` (nothing changed) when
    /// the deposit cannot land (below the existential deposit for a payer without an
    /// account), in which case the charge stays final as before spec 469.
    fn refund_alpha_payer(
        coldkey: &AccountIdOf<T>,
        netuid: NetUid,
        tao_amount: TaoBalance,
    ) -> Option<TaoBalance>;
    /// Pay the final TAO of an alpha-paid fee, left on the `netuid` subnet account by the
    /// fee sale, to the block author.
    fn deposit_alpha_fee(netuid: NetUid, tao_amount: TaoBalance);
    fn get_all_netuids_for_coldkey_and_hotkey(
        coldkey: &AccountIdOf<T>,
        hotkey: &AccountIdOf<T>,
    ) -> Vec<NetUid>;
}

/// Pays transaction fees to the block author. Without an author that can receive them, the
/// fees are removed under the global TAO removal mode.
pub struct TransactionFeeHandler<T>(core::marker::PhantomData<T>);
impl<T> Default for TransactionFeeHandler<T> {
    fn default() -> Self {
        Self(core::marker::PhantomData)
    }
}

type BalancesImbalanceOf<T> = FungibleImbalance<
    <T as pallet_balances::Config>::Balance,
    DecreaseIssuance<AccountIdOf<T>, pallet_balances::Pallet<T>>,
    IncreaseIssuance<AccountIdOf<T>, pallet_balances::Pallet<T>>,
>;

impl<T> OnUnbalanced<BalancesImbalanceOf<T>> for TransactionFeeHandler<T>
where
    T: frame_system::Config
        + pallet_balances::Config
        + pallet_subtensor::Config
        + AuthorshipInfo<AccountIdOf<T>>,
    <T as pallet_balances::Config>::Balance: Into<TaoBalance> + Copy,
{
    fn on_nonzero_unbalanced(imbalance: BalancesImbalanceOf<T>) {
        // Pay block author
        let imbalance = match T::author() {
            Some(author) => {
                match <pallet_balances::Pallet<T> as Balanced<_>>::resolve(&author, imbalance) {
                    Ok(()) => return,
                    Err(imbalance) => imbalance,
                }
            }
            None => imbalance,
        };
        // Fallback: no author, or the author account cannot receive it. Imbalance drop
        // lowers Balances issuance; route Subtensor TI + counters through the global
        // burn/recycle switch (counted once).
        let amount: TaoBalance = imbalance.peek().into();
        pallet_subtensor::Pallet::<T>::note_tao_removal(amount);
        drop(imbalance);
    }
}

impl<T> TransactionFeeHandler<T>
where
    T: frame_system::Config + pallet_subtensor::Config,
{
    /// The fee sale is an exit like any other: it may not sell a subnet's alpha while its
    /// token is disabled, nor root stake still inside `RootStakeUnlockInterval`. Since
    /// spec 469 the unused part of the fee comes back to the payer as TAO, so without
    /// these gates the fee path would be a fee-free, hold-exempt exit.
    fn alpha_fee_source_may_leave(
        coldkey: &AccountIdOf<T>,
        hotkey: &AccountIdOf<T>,
        netuid: NetUid,
    ) -> bool {
        pallet_subtensor::SubtokenEnabled::<T>::get(netuid)
            && (!netuid.is_root()
                || pallet_subtensor::Pallet::<T>::ensure_root_stake_unlocked(coldkey, hotkey)
                    .is_ok())
    }
}

/// Handle Alpha fees
impl<T> AlphaFeeHandler<T> for TransactionFeeHandler<T>
where
    T: AuthorshipInfo<AccountIdOf<T>>,
    T: frame_system::Config,
    T: pallet_subtensor::Config,
    T: pallet_subtensor_swap::Config,
{
    /// This function checks if tao_amount fee can be withdraw in Alpha currency
    /// by converting Alpha to TAO using the current pool conditions.
    ///
    /// If this function returns true, the transaction will be added to the mempool
    /// and Alpha will be withdraw from the account, no matter whether transaction
    /// is successful or not.
    ///
    /// If this function returns true, but at the time of execution the Alpha price
    /// changes and it becomes impossible to pay tx fee with the Alpha balance,
    /// the transaction still executes and all Alpha is withdrawn from the account.
    fn can_withdraw_in_alpha(
        coldkey: &AccountIdOf<T>,
        alpha_vec: &[(AccountIdOf<T>, NetUid)],
        tao_amount: TaoBalance,
    ) -> bool {
        if alpha_vec.len() != 1 {
            // Multi-subnet alpha fee deduction is prohibited.
            return false;
        }

        if let Some((hotkey, netuid)) = alpha_vec.first() {
            // Only free (non-collateral, non-conviction-locked) alpha may pay fees.
            // Using total stake here lets a fully bonded miner erode MinerCollateral
            // via failed remove-stake spam while locked accounting stays unchanged.
            let available = pallet_subtensor::Pallet::<T>::available_to_unstake_from_hotkey(
                coldkey, hotkey, *netuid,
            );
            let alpha_fee = pallet_subtensor_swap::Pallet::<T>::get_alpha_amount_for_tao(
                *netuid,
                tao_amount.into(),
            );
            !alpha_fee.is_zero()
                && available >= alpha_fee
                && Self::alpha_fee_source_may_leave(coldkey, hotkey, *netuid)
        } else {
            false
        }
    }

    fn withdraw_in_alpha(
        coldkey: &AccountIdOf<T>,
        alpha_vec: &[(AccountIdOf<T>, NetUid)],
        tao_amount: TaoBalance,
    ) -> Result<(AlphaBalance, TaoBalance, NetUid), TransactionValidityError> {
        if alpha_vec.len() != 1 {
            return Err(InvalidTransaction::Payment.into());
        }

        if let Some((hotkey, netuid)) = alpha_vec.first() {
            let available = pallet_subtensor::Pallet::<T>::available_to_unstake_from_hotkey(
                coldkey, hotkey, *netuid,
            );
            let mut alpha_equivalent = pallet_subtensor_swap::Pallet::<T>::get_alpha_amount_for_tao(
                *netuid,
                tao_amount.into(),
            );
            if alpha_equivalent.is_zero() {
                alpha_equivalent = available;
            }
            let alpha_fee = alpha_equivalent.min(available);
            if alpha_fee.is_zero() || !Self::alpha_fee_source_may_leave(coldkey, hotkey, *netuid) {
                return Err(InvalidTransaction::Payment.into());
            }

            // Sell the Alpha fee and leave the resulting TAO on the subnet account until
            // `correct_and_deposit_fee` refunds the unused part to the payer and pays the rest
            // to the block author. This avoids relying on the payer having enough TAO to keep
            // an account alive. The storage transaction rolls back the Alpha withdrawal and
            // AMM updates if the sale fails.
            with_transaction(
                || -> TransactionOutcome<Result<TaoBalance, DispatchError>> {
                    let Some(subnet_account) =
                        pallet_subtensor::Pallet::<T>::get_subnet_account_id(*netuid)
                    else {
                        return TransactionOutcome::Rollback(Err(
                            pallet_subtensor::Error::<T>::SubnetNotExists.into(),
                        ));
                    };
                    match pallet_subtensor::Pallet::<T>::unstake_from_subnet(
                        hotkey,
                        coldkey,
                        &subnet_account,
                        *netuid,
                        alpha_fee,
                        0.into(),
                        true,
                        true,
                    ) {
                        Ok(tao_amount) => TransactionOutcome::Commit(Ok(tao_amount)),
                        Err(err) => TransactionOutcome::Rollback(Err(err)),
                    }
                },
            )
            .map(|tao_amount| (alpha_fee, tao_amount, *netuid))
            .map_err(|err| {
                log::warn!("Error withdrawing transaction fee in alpha: {err:?}");
                InvalidTransaction::Payment.into()
            })
        } else {
            Err(InvalidTransaction::Payment.into())
        }
    }

    fn refund_alpha_payer(
        coldkey: &AccountIdOf<T>,
        netuid: NetUid,
        tao_amount: TaoBalance,
    ) -> Option<TaoBalance> {
        if tao_amount.is_zero() {
            return None;
        }
        // A deposit that cannot land (no account to hold it) fails without moving anything.
        pallet_subtensor::Pallet::<T>::transfer_tao_from_subnet(netuid, coldkey, tao_amount)
            .map(|()| tao_amount)
            .map_err(|err| log::debug!("Alpha fee refund not applied, charge stays final: {err:?}"))
            .ok()
    }

    fn deposit_alpha_fee(netuid: NetUid, tao_amount: TaoBalance) {
        if tao_amount.is_zero() {
            return;
        }
        // Pay block author
        if let Some(author) = T::author()
            && pallet_subtensor::Pallet::<T>::transfer_tao_from_subnet(netuid, &author, tao_amount)
                .is_ok()
        {
            return;
        }
        // Fallback: no author, or the author account cannot receive it. Remove the TAO under
        // the global burn/recycle switch.
        let removed = pallet_subtensor::Pallet::<T>::get_subnet_account_id(netuid)
            .ok_or_else(|| pallet_subtensor::Error::<T>::SubnetNotExists.into())
            .and_then(|subnet_account| {
                pallet_subtensor::Pallet::<T>::recycle_or_burn_tao(&subnet_account, tao_amount)
            });
        if let Err(err) = removed {
            log::warn!("Error removing transaction fee paid in alpha: {err:?}");
        }
    }

    fn get_all_netuids_for_coldkey_and_hotkey(
        coldkey: &AccountIdOf<T>,
        hotkey: &AccountIdOf<T>,
    ) -> Vec<NetUid> {
        pallet_subtensor::Pallet::<T>::alpha_iter_prefix((hotkey, coldkey))
            .map(|(netuid, _)| netuid)
            .filter(|netuid| pallet_subtensor::SubtokenEnabled::<T>::get(netuid))
            .filter(|netuid| {
                pallet_subtensor::Pallet::<T>::get_stake_for_hotkey_and_coldkey_on_subnet(
                    hotkey, coldkey, *netuid,
                ) != 0.into()
            })
            .collect()
    }
}

/// Enum that describes either a withdrawn amount of transaction fee in TAO or
/// the exact charged Alpha amount.
pub enum WithdrawnFee<T: frame_system::Config, F: Balanced<AccountIdOf<T>>> {
    // Contains withdrawn TAO amount
    Tao(Credit<AccountIdOf<T>, F>),
    // Contains withdrawn Alpha amount and resulting swapped TAO
    Alpha((AlphaBalance, TaoBalance, NetUid)),
}

/// Custom OnChargeTransaction implementation based on standard FungibleAdapter from transaction_payment
/// FRAME pallet
///
pub struct SubtensorTxFeeHandler<F, OU>(PhantomData<(F, OU)>);

pub struct SubtensorEvmFeeHandler<F, OU>(PhantomData<(F, OU)>);

enum AlphaFeeTarget<'a, AccountId> {
    Single(&'a AccountId, NetUid),
    AllForHotkey(&'a AccountId),
}

/// This implementation contains the list of calls that require paying transaction
/// fees in Alpha
impl<F, OU> SubtensorTxFeeHandler<F, OU> {
    fn alpha_fee_target<T>(call: &CallOf<T>) -> Option<AlphaFeeTarget<'_, AccountIdOf<T>>>
    where
        T: frame_system::Config + pallet_subtensor::Config,
        CallOf<T>: IsSubType<pallet_subtensor::Call<T>>,
    {
        match call.is_sub_type() {
            Some(SubtensorCall::remove_stake { hotkey, netuid, .. })
            | Some(SubtensorCall::remove_stake_limit { hotkey, netuid, .. })
            | Some(SubtensorCall::remove_stake_full_limit { hotkey, netuid, .. })
            | Some(SubtensorCall::recycle_alpha { hotkey, netuid, .. })
            | Some(SubtensorCall::burn_alpha { hotkey, netuid, .. }) => {
                Some(AlphaFeeTarget::Single(hotkey, *netuid))
            }
            Some(SubtensorCall::unstake_all { hotkey, .. })
            | Some(SubtensorCall::unstake_all_alpha { hotkey, .. }) => {
                Some(AlphaFeeTarget::AllForHotkey(hotkey))
            }
            Some(SubtensorCall::move_stake {
                origin_hotkey,
                origin_netuid,
                ..
            })
            | Some(SubtensorCall::move_stake_limit {
                origin_hotkey,
                origin_netuid,
                ..
            })
            | Some(SubtensorCall::transfer_stake_and_hotkey {
                origin_hotkey,
                origin_netuid,
                ..
            }) => Some(AlphaFeeTarget::Single(origin_hotkey, *origin_netuid)),
            Some(SubtensorCall::transfer_stake {
                hotkey,
                origin_netuid,
                ..
            })
            | Some(SubtensorCall::swap_stake {
                hotkey,
                origin_netuid,
                ..
            })
            | Some(SubtensorCall::swap_stake_limit {
                hotkey,
                origin_netuid,
                ..
            }) => Some(AlphaFeeTarget::Single(hotkey, *origin_netuid)),
            Some(SubtensorCall::swap_hotkey { hotkey, netuid, .. })
            | Some(SubtensorCall::swap_hotkey_v2 { hotkey, netuid, .. }) => match netuid {
                Some(netuid) => Some(AlphaFeeTarget::Single(hotkey, *netuid)),
                None => Some(AlphaFeeTarget::AllForHotkey(hotkey)),
            },
            _ => None,
        }
    }

    /// Returns Vec<(hotkey, netuid)> if the given call should pay fees in Alpha instead of TAO.
    /// The vector represents all subnets where this hotkey has any alpha stake. Fees will be
    /// distributed evenly between subnets in case of multiple subnets.
    pub fn fees_in_alpha<T>(who: &AccountIdOf<T>, call: &CallOf<T>) -> Vec<(AccountIdOf<T>, NetUid)>
    where
        T: frame_system::Config + pallet_subtensor::Config,
        CallOf<T>: IsSubType<pallet_subtensor::Call<T>>,
        OU: AlphaFeeHandler<T>,
    {
        match Self::alpha_fee_target::<T>(call) {
            Some(AlphaFeeTarget::Single(hotkey, netuid)) => {
                sp_std::vec![(hotkey.clone(), netuid)]
            }
            Some(AlphaFeeTarget::AllForHotkey(hotkey)) => {
                OU::get_all_netuids_for_coldkey_and_hotkey(who, hotkey)
                    .into_iter()
                    .map(|netuid| (hotkey.clone(), netuid))
                    .collect()
            }
            None => Vec::new(),
        }
    }
}

impl<T, F, OU> OnChargeTransaction<T> for SubtensorTxFeeHandler<F, OU>
where
    T: PTPConfig + pallet_subtensor::Config,
    CallOf<T>: IsSubType<pallet_subtensor::Call<T>>,
    F: Balanced<T::AccountId>,
    OU: OnUnbalanced<Credit<T::AccountId, F>> + AlphaFeeHandler<T>,
    <F as Inspect<AccountIdOf<T>>>::Balance: Into<TaoBalance> + From<TaoBalance>,
{
    type LiquidityInfo = Option<WithdrawnFee<T, F>>;
    type Balance = <F as Inspect<<T as frame_system::Config>::AccountId>>::Balance;

    fn withdraw_fee(
        who: &AccountIdOf<T>,
        call: &CallOf<T>,
        _dispatch_info: &DispatchInfoOf<CallOf<T>>,
        fee: Self::Balance,
        _tip: Self::Balance,
    ) -> Result<Self::LiquidityInfo, TransactionValidityError> {
        if fee.is_zero() {
            return Ok(None);
        }

        // Traditional fees in TAO
        match F::withdraw(
            who,
            fee,
            Precision::Exact,
            frame_support::traits::tokens::Preservation::Preserve,
            frame_support::traits::tokens::Fortitude::Polite,
        ) {
            Ok(imbalance) => {
                pallet_subtensor::Pallet::<T>::begin_coldkey_swap_fee_refund(who, false);
                Ok(Some(WithdrawnFee::Tao(imbalance)))
            }
            Err(_) => {
                let alpha_vec = Self::fees_in_alpha::<T>(who, call);
                if !alpha_vec.is_empty() {
                    let fee_u64: u64 = fee.saturated_into::<u64>();
                    let (alpha_fee, tao_amount, netuid) =
                        OU::withdraw_in_alpha(who, &alpha_vec, fee_u64.into())?;
                    return Ok(Some(WithdrawnFee::Alpha((alpha_fee, tao_amount, netuid))));
                }
                Err(InvalidTransaction::Payment.into())
            }
        }
    }

    fn can_withdraw_fee(
        who: &AccountIdOf<T>,
        call: &CallOf<T>,
        _dispatch_info: &DispatchInfoOf<CallOf<T>>,
        fee: Self::Balance,
        _tip: Self::Balance,
    ) -> Result<(), TransactionValidityError> {
        if fee.is_zero() {
            return Ok(());
        }

        // Prefer traditional fees in TAO
        match F::can_withdraw(who, fee) {
            WithdrawConsequence::Success => Ok(()),
            _ => {
                // Fallback to fees in Alpha if possible
                let alpha_vec = Self::fees_in_alpha::<T>(who, call);
                if !alpha_vec.is_empty() {
                    let fee_u64: u64 = fee.saturated_into::<u64>();
                    if OU::can_withdraw_in_alpha(who, &alpha_vec, fee_u64.into()) {
                        return Ok(());
                    }
                }
                Err(InvalidTransaction::Payment.into())
            }
        }
    }

    fn correct_and_deposit_fee(
        who: &AccountIdOf<T>,
        _dispatch_info: &DispatchInfoOf<CallOf<T>>,
        _post_info: &PostDispatchInfoOf<CallOf<T>>,
        corrected_fee: Self::Balance,
        tip: Self::Balance,
        already_withdrawn: Self::LiquidityInfo,
    ) -> Result<(), TransactionValidityError> {
        if let Some(withdrawn) = already_withdrawn {
            // Fee may be paid in TAO or in Alpha. Only refund and update total issuance for
            // TAO fees because Alpha fees are charged precisely and do not need any adjustments
            match withdrawn {
                WithdrawnFee::Tao(paid) => {
                    // Calculate how much refund we should return
                    let refund_amount = paid.peek().saturating_sub(corrected_fee);
                    let recipient =
                        pallet_subtensor::Pallet::<T>::take_coldkey_swap_fee_refund_target(false)
                            .unwrap_or_else(|| who.clone());
                    // A successful swap moves the fee refund along with the free balance.
                    let refund_imbalance =
                        if recipient != *who || F::total_balance(who) > F::Balance::zero() {
                            F::deposit(&recipient, refund_amount, Precision::BestEffort)
                                .unwrap_or_else(|_| Debt::<T::AccountId, F>::zero())
                        } else {
                            Debt::<T::AccountId, F>::zero()
                        };
                    // merge the imbalance caused by paying the fees and refunding parts of it again.
                    let adjusted_paid: Credit<T::AccountId, F> =
                        paid.offset(refund_imbalance).same().map_err(|_| {
                            TransactionValidityError::Invalid(InvalidTransaction::Payment)
                        })?;
                    // Call someone else to handle the imbalance (fee and tip separately)
                    let (tip, fee) = adjusted_paid.split(tip);
                    OU::on_unbalanceds(Some(fee).into_iter().chain(Some(tip)));
                }
                WithdrawnFee::Alpha((alpha_fee, tao_amount, netuid)) => {
                    // Spec 469: alpha payers are refunded like TAO payers. The alpha sold at
                    // withdraw covered the declared fee; the TAO the call did not use goes
                    // back to the payer and the rest goes to the block author. A refund too
                    // small to open an account for a payer without one fails and the charge
                    // stays final.
                    let refund_tao = tao_amount.saturating_sub(corrected_fee.into());
                    let refunded =
                        OU::refund_alpha_payer(who, netuid, refund_tao).unwrap_or_default();
                    let charged = tao_amount.saturating_sub(refunded);
                    OU::deposit_alpha_fee(netuid, charged);
                    frame_system::Pallet::<T>::deposit_event(
                        pallet_subtensor::Event::<T>::TransactionFeePaidWithAlpha {
                            who: who.clone(),
                            netuid,
                            alpha_fee,
                            tao_amount: charged,
                        },
                    );
                }
            }
        }

        Ok(())
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn endow_account(who: &AccountIdOf<T>, amount: Self::Balance) {
        let _ = F::deposit(who, amount, Precision::BestEffort);
    }

    #[cfg(feature = "runtime-benchmarks")]
    fn minimum_balance() -> Self::Balance {
        F::minimum_balance()
    }
}

impl<T, F, OU> OnChargeEVMTransaction<T> for SubtensorEvmFeeHandler<F, OU>
where
    T: EvmConfig + pallet_subtensor::Config,
    F: Balanced<T::AccountId>,
    OU: OnUnbalanced<Credit<T::AccountId, F>>,
    T::AddressMapping: AddressMapping<T::AccountId>,
    <F as Inspect<T::AccountId>>::Balance: From<TaoBalance> + Into<TaoBalance>,
{
    type LiquidityInfo = Option<Credit<T::AccountId, F>>;

    fn withdraw_fee(
        who: &H160,
        fee: EvmBalance,
    ) -> Result<Self::LiquidityInfo, pallet_evm::Error<T>> {
        if fee.into_u256().is_zero() {
            return Ok(None);
        }

        let account_id = <T::AddressMapping as AddressMapping<T::AccountId>>::into_account_id(*who);
        let fee_sub = T::BalanceConverter::into_substrate_balance(fee)
            .ok_or(pallet_evm::Error::<T>::FeeOverflow)?;

        let imbalance = F::withdraw(
            &account_id,
            TaoBalance::from(fee_sub.into_u64_saturating()).into(),
            Precision::Exact,
            frame_support::traits::tokens::Preservation::Preserve,
            frame_support::traits::tokens::Fortitude::Polite,
        )
        .map_err(|_| pallet_evm::Error::<T>::BalanceLow)?;

        pallet_subtensor::Pallet::<T>::begin_coldkey_swap_fee_refund(&account_id, true);
        Ok(Some(imbalance))
    }

    fn correct_and_deposit_fee(
        who: &H160,
        corrected_fee: EvmBalance,
        base_fee: EvmBalance,
        already_withdrawn: Self::LiquidityInfo,
    ) -> Self::LiquidityInfo {
        if let Some(paid) = already_withdrawn {
            let recipient =
                pallet_subtensor::Pallet::<T>::take_coldkey_swap_fee_refund_target(true)
                    .unwrap_or_else(|| {
                        <T::AddressMapping as AddressMapping<T::AccountId>>::into_account_id(*who)
                    });
            let corrected_fee_sub = T::BalanceConverter::into_substrate_balance(corrected_fee)
                .unwrap_or_else(|| 0u64.into());
            let refund_amount = paid
                .peek()
                .saturating_sub(TaoBalance::from(corrected_fee_sub.into_u64_saturating()).into());
            let refund_imbalance = F::deposit(&recipient, refund_amount, Precision::BestEffort)
                .unwrap_or_else(|_| Debt::<T::AccountId, F>::zero());
            let adjusted_paid = paid
                .offset(refund_imbalance)
                .same()
                .unwrap_or_else(|_| Credit::<T::AccountId, F>::zero());
            let base_fee_sub = T::BalanceConverter::into_substrate_balance(base_fee)
                .unwrap_or_else(|| 0u64.into());
            let (base_fee_credit, tip) =
                adjusted_paid.split(TaoBalance::from(base_fee_sub.into_u64_saturating()).into());
            OU::on_unbalanced(base_fee_credit);
            return Some(tip);
        }

        None
    }

    fn pay_priority_fee(tip: Self::LiquidityInfo) {
        if let Some(tip) = tip {
            OU::on_unbalanced(tip);
        }
    }
}
