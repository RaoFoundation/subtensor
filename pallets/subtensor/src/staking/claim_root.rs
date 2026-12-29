use super::basket_flush::{BasketFlushWork, MAX_BASKET_ROWS};
use super::*;
use crate::migrations::migrate_alpha_v2::retired::Alpha;
use crate::rpc_info::basket_info::BasketRedeemPreview;
use crate::weights::WeightInfo;
use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use frame_support::dispatch::{DispatchResultWithPostInfo, Pays};
use frame_support::storage::{TransactionOutcome, with_storage_layer, with_transaction};
use frame_support::weights::{Weight, WeightMeter};
use scale_info::TypeInfo;
use sp_core::Get;
use sp_runtime::DispatchError;
use sp_runtime::traits::{AccountIdConversion, Zero};
use sp_std::collections::btree_map::BTreeMap;
use sp_std::collections::btree_set::BTreeSet;
use substrate_fixed::types::{I96F32, U64F64};
use subtensor_runtime_common::clear_prefix_with_meter;
use subtensor_swap_interface::{SwapFailureKind, SwapHandler};

/// A drained fund (shares outstanding but NAV marked at zero) may revive via a par mint
/// only when the stale shares are rounding dust: at most `value / DRAINED_FUND_DUST_DIVISOR`
/// (so stale holders capture <= ~1% of the reviving deposit).
const DRAINED_FUND_DUST_DIVISOR: u64 = 100;

/// Work actually performed by a fund-level root claim, used to size post-dispatch weight
/// (and aggregated across hotkeys for coldkey-wide claims).
#[derive(Default, Clone, Copy)]
pub struct RootClaimOutcome {
    /// TAO realized and staked back to root for the staker.
    pub tao: u64,
    /// Escrow holding rows scanned (each is a sim-swap valuation plus reads).
    pub rows: u32,
    /// Holdings actually redeemed (pro-rata take > 0: a swap plus stake writes).
    pub realized: u32,
    /// Dust holdings consolidated into the root slot (one swap each).
    pub swept: u32,
    /// Work spent flushing the hotkey's pending dividend credits before redeeming (priced
    /// by `basket_flush_weight`, the model every flushing extrinsic shares).
    pub flush: BasketFlushWork,
}

impl RootClaimOutcome {
    fn accumulate(&mut self, other: Self) {
        self.tao = self.tao.saturating_add(other.tao);
        self.rows = self.rows.saturating_add(other.rows);
        self.realized = self.realized.saturating_add(other.realized);
        self.swept = self.swept.saturating_add(other.swept);
        self.flush = self.flush.saturating_add(other.flush);
    }
}

/// Floor on the `AutoStakeDestination` read budget for full-exit `redeem_basket` cleanup
/// (`redeem_basket_cleanup_weight` scales up with `SubnetLimit` if governance raises it higher).
pub const MAX_REDEEM_CLEANUP_AUTO_STAKE_SCAN: u64 = 256;

/// What sizes one single-hotkey claim: the fund's stored rows and its queued dividend
/// credits, as [`Pallet::root_claim_hotkey_work`] counts them.
#[crate::freeze_struct("739bb67f671c1c30")]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct RootClaimHotkeyWork {
    /// Escrow rows the fund holds (raw storage rows, so a row that reads as zero counts).
    pub rows: u32,
    /// Queued dividend credits.
    pub queued: u32,
    /// Queued credits on a subnet where the fund holds no row. Each one can open a row
    /// while the claim settles the queue.
    pub new_rows: u32,
}

impl RootClaimHotkeyWork {
    /// Claim units: one for the validator, and one for each row the fund has now or can
    /// get from its queue. The validator unit also covers the root cash slot, which a
    /// claim or a deposit can open once.
    pub fn units(&self) -> u32 {
        1u32.saturating_add(self.rows).saturating_add(self.new_rows)
    }
}

/// One fund row as a claim sees it before redeeming: its pre-sale realizable quote, whether
/// the pool is terminally shallow (written off instead of sold), and whether this claim
/// leaves it in the fund as dust (see [`Pallet::basket_row_is_claim_dust`]).
pub(crate) struct ValuedHolding {
    pub(crate) netuid: NetUid,
    pub(crate) alpha: AlphaBalance,
    /// Pre-sale realizable quote (what a sale of the whole row would fetch now).
    pub(crate) value: u64,
    /// The same, capped at the fast-anchor value of the alpha
    /// ([`Pallet::anchored_basket_holding_value`]): what a same-block pump cannot move.
    /// Used only to decide whether the row is dust for this claim.
    pub(crate) anchored: u64,
    pub(crate) terminal_garbage: bool,
    pub(crate) dust: bool,
}

/// Share counts for one basket redemption (`to_burn <= owed <= total`).
#[derive(Clone, Copy)]
struct BasketShareSlice {
    to_burn: u64,
    owed: u64,
    total: u64,
}

/// Where basket redemption proceeds settle.
#[derive(Clone, Copy)]
enum BasketPayout {
    /// Compound realized TAO into root stake on the same validator (`claim_root*`).
    RootStake,
    /// Credit realized TAO to the caller's free balance with a minimum TAO floor (`redeem_basket`).
    FreeBalance(TaoBalance),
}

impl<T: Config> Pallet<T> {
    /// Reject basket / root-stake mutations and subnet dissolution while the
    /// `migrate_seed_beta_basket_v2` cursor is present. Deposits, claims, swaps, root stake
    /// add/remove/transfer, and dissolution hard-error here.
    pub(crate) fn ensure_beta_basket_seed_idle() -> Result<(), Error<T>> {
        ensure!(
            !crate::migrations::migrate_seed_beta_basket::seed_beta_basket_v2_in_progress::<T>(),
            Error::<T>::BetaBasketSeedInProgress
        );
        Ok(())
    }

    /// The single global escrow coldkey that custodies every validator's basket.
    ///
    /// A validator's basket (fund) holdings are positions `(validator_hotkey, this_account,
    /// netuid)` in the normal alpha share pool, so they count toward each validator's stake and
    /// compound with that validator's dividends, while the account itself stays inert (no user
    /// controls it). A single global coldkey is used deliberately: positions stay distinct per
    /// validator via the hotkey key, and hotkey swaps migrate them by value automatically.
    pub fn get_beta_escrow_account_id() -> T::AccountId {
        T::SubtensorPalletId::get().into_sub_account_truncating(b"beta/esc")
    }

    /// A validator's basket holdings: every `(netuid, alpha)` position the escrow custodies for
    /// this hotkey, including the root slot (the fund's TAO/cash position, valued 1:1).
    pub fn get_basket_holdings(hotkey: &T::AccountId) -> Vec<(NetUid, AlphaBalance)> {
        let escrow = Self::get_beta_escrow_account_id();
        Self::alpha_iter_prefix((hotkey, &escrow))
            .map(|(netuid, _)| {
                let alpha =
                    Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, netuid);
                (netuid, alpha)
            })
            .filter(|(_, alpha)| !alpha.is_zero())
            .collect()
    }

    /// `a * b / denom` computed in u128 so the u64*u64 product cannot overflow, saturated
    /// back to u64 (a u64*u64 product can exceed U96F32's 96 integer bits at chain-scale
    /// magnitudes, which would silently saturate fixed-point math). Returns 0 when `denom`
    /// is zero.
    pub(crate) fn mul_div_u64(a: u64, b: u64, denom: u64) -> u64 {
        u128::from(a)
            .saturating_mul(u128::from(b))
            .checked_div(u128::from(denom))
            .unwrap_or(0)
            .min(u128::from(u64::MAX)) as u64
    }

    /// Fund shares to mint for `value` TAO of realizable value entering a fund with
    /// pre-deposit NAV `nav_before` and `shares_outstanding` (`P`) shares outstanding:
    /// `value * P / N` (deposit-at-NAV, so existing holders are neither diluted nor
    /// gifted). First deposit mints at par.
    pub(super) fn basket_shares_for_value(
        value: u64,
        nav_before: u64,
        shares_outstanding: u64,
    ) -> u64 {
        if shares_outstanding == 0 {
            // Genuine first deposit: mint at par (1 share per TAO of value added).
            return value;
        }
        if nav_before == 0 {
            // Shares are outstanding but the fund marks to zero, so there is no NAV to
            // price a mint against. A par mint would hand the stale holders
            // `S_old / (S_old + minted)` of the fresh deposit. Tolerate that only when
            // the stale shares are rounding dust left by a full drain, so a drained fund
            // can revive; otherwise mint nothing and let the caller reject or recycle
            // the deposit rather than misprice it.
            if shares_outstanding <= value.saturating_div(DRAINED_FUND_DUST_DIVISOR) {
                return value;
            }
            return 0;
        }
        Self::mul_div_u64(value, shares_outstanding, nav_before)
    }

    /// Flush recycles iff this is false. Keep when real stakers exist, or when
    /// escrow cash earned a dividend for an existing fund (shares > 0). A
    /// shareless escrow-only credit cannot mint (`value / 0` → 0) and must not
    /// sit in the queue forever.
    pub(crate) fn can_keep_basket_dividend(total_root: u64, escrow_root: u64, shares: u64) -> bool {
        total_root > 0 || (escrow_root > 0 && shares > 0)
    }

    /// Shared tail of both dividend deposit flows: attribute the value added between real
    /// stakers and the fund's own escrow slot, price new shares after the fund's own yield, and
    /// advance the per-validator claimable rate. Errors on a dust deposit so the caller rolls
    /// back and re-queues (or recycles only when the credit is unapportionable).
    pub(super) fn mint_basket_dividend_shares(
        hotkey: &T::AccountId,
        nav_before: u64,
        value_added: u64,
        total_root: u64,
        escrow_root: u64,
    ) -> DispatchResult {
        let shares_outstanding: u64 = BasketShares::<T>::get(hotkey);
        ensure!(
            Self::can_keep_basket_dividend(total_root, escrow_root, shares_outstanding),
            DispatchError::Other("basket deposit unapportionable")
        );

        // Attribution: the dividend was earned by the whole root stake, escrow slot
        // included. Only the real stakers' fraction mints shares; the escrow slot's
        // fraction stays unminted so its value raises N/P for existing share holders
        // (the fund's own cash yield belongs to the fund).
        let stakers_value: u64 = Self::mul_div_u64(
            value_added,
            total_root,
            total_root.saturating_add(escrow_root),
        );

        // Let x be the real stakers' value and y the fund's own yield. New shares s must
        // satisfy s * (N + x + y) / (P + s) = x, hence s = x * P / (N + y).
        // Pricing at N instead would give the newcomers part of the incumbents' y.
        let fund_yield = value_added.saturating_sub(stakers_value);
        let mint_nav = nav_before
            .checked_add(fund_yield)
            .ok_or(sp_runtime::ArithmeticError::Overflow)?;
        let shares: u64 =
            Self::basket_shares_for_value(stakers_value, mint_nav, shares_outstanding);

        // Per-staker claimable rate increment: fund shares per unit of root stake.
        let increment: I96F32 = I96F32::saturating_from_num(shares)
            .checked_div(I96F32::saturating_from_num(total_root))
            .unwrap_or(I96F32::saturating_from_num(0));

        // Escrow-only keep: same predicate as flush recycle. The credit already
        // raised the holding (and NAV); minting nothing is correct.
        let escrow_only = total_root == 0;
        ensure!(
            escrow_only || (shares > 0 && increment != I96F32::saturating_from_num(0)),
            DispatchError::Other("basket deposit too small")
        );

        if escrow_only {
            BasketDepositedTao::<T>::mutate(hotkey, |total| {
                *total = total.saturating_add(value_added.into())
            });
            Self::deposit_event(Event::BasketDeposited {
                hotkey: hotkey.clone(),
                tao: value_added.into(),
                shares: 0,
            });
            return Ok(());
        }

        // Do not create claimable shares that the supply cannot represent. The enclosing
        // deposit transaction rolls back and re-queues the credit on overflow.
        let shares_after = shares_outstanding
            .checked_add(shares)
            .ok_or(sp_runtime::ArithmeticError::Overflow)?;

        // `mint_nav == 0` with outstanding shares means `basket_shares_for_value`
        // took its dust-revival branch: this par mint starts a new fund life, so the
        // previous life's display baseline/TWR must not describe it.
        if mint_nav == 0 && shares_outstanding > 0 {
            Self::retire_beta_display_state(hotkey);
        }

        BasketShares::<T>::insert(hotkey, shares_after);
        BasketRate::<T>::mutate(hotkey, |rate| *rate = rate.saturating_add(increment));
        // Canonical staker total-return series (display state, see `BasketTwr`).
        Self::accrue_basket_twr(hotkey, stakers_value, total_root);
        BasketDepositedTao::<T>::mutate(hotkey, |total| {
            *total = total.saturating_add(value_added.into())
        });

        Self::deposit_event(Event::BasketDeposited {
            hotkey: hotkey.clone(),
            tao: value_added.into(),
            shares,
        });

        Ok(())
    }

    /// How a direct deposit is split across a fund, given its valued holdings (from
    /// [`Self::try_valued_basket_holdings`]).
    ///
    /// A fund with holdings is *mirrored*: each holding's slice is its realizable TAO value
    /// as a share of NAV, so the deposit buys exactly the exposure the fund already has.
    /// This is what makes a deposit's new shares a fair claim on the existing portfolio: a
    /// depositor could otherwise depress one holding, mint shares at the lower NAV without
    /// buying any of it, and redeem the recovery. Inflows never change composition; only
    /// [`Self::do_swap_basket`] does.
    ///
    /// A fund with no holdings has nothing to mirror. Its first deposit is held as TAO in
    /// the fund's root (cash) slot, valued 1:1, so the fund opens at par with no trade and no
    /// price impact on any pool; it takes on subnet exposure only as dividends arrive as
    /// alpha or the validator trades.
    ///
    /// A holding whose realizable value is zero (terminal garbage or unpriceable dust) has
    /// no fair slice and is left out of the mirror: it contributes nothing to the NAV the
    /// shares are priced at, so the deposit buys nothing of it and the new shares are owed
    /// nothing from it. Before spec 468 one such row made every deposit into the fund fail
    /// with `AmountTooLow`. A fund whose every row is worthless is treated like an empty
    /// fund. Every returned slice weight is positive, so the weight sum is positive.
    pub(super) fn basket_deployment_split(
        valued_holdings: &[(NetUid, AlphaBalance, u64)],
    ) -> Result<Vec<(NetUid, u64)>, DispatchError> {
        let split: Vec<(NetUid, u64)> = valued_holdings
            .iter()
            .filter(|(_, _, value)| *value > 0)
            .map(|(netuid, _, value)| (*netuid, *value))
            .collect();
        if split.is_empty() {
            return Ok(vec![(NetUid::ROOT, 1)]);
        }
        Ok(split)
    }

    /// The direct-deposit engine: values the fund's holdings once, splits `tao` across them
    /// by realizable value ([`Self::basket_deployment_split`]), moves each slice from
    /// `coldkey` to the destination subnet account, buys that subnet's alpha into the escrow
    /// position (swap fees charged), and holds a root-slot slice as root stake (TAO at 1:1,
    /// mirroring `swap_tao_for_alpha`'s reserve bookkeeping by hand). The last slot absorbs
    /// the rounding remainder so the split sums exactly. Each buy is booked as protocol
    /// inflow: claims book the escrow's sells as outflow regardless of how the alpha
    /// entered, so entries must record the matching inflow or round trips skew the flow EMA.
    ///
    /// The deposit must buy every mirrored holding: a slice that rounds to zero TAO, or a
    /// buy that rounds to zero alpha, rejects the deposit (`AmountTooLow`) — otherwise a
    /// heavily discounted holding would reopen the free-repricing window at integer
    /// precision, or the deposit would silently donate TAO to a pool.
    ///
    /// Returns `(nav_before, value_added, valued_holdings)`: the realizable NAV snapshotted
    /// immediately before the buys (the same valuation the split is taken from), the
    /// realizable NAV the deployment actually added (ΔNAV, post-buy minus pre-buy), and the
    /// pre-buy valuation of every holding so the caller can tell which rows the mirror
    /// bought. Both snapshots are marked identically in the same block, so the difference
    /// isolates exactly this deposit's effect — the deposit bears its own buy slippage/fees
    /// (a realizable delta is bounded by the TAO deployed, never amplified by the buys' own
    /// price impact on existing holdings the way a spot delta would be).
    ///
    /// Not transactional by itself: the caller runs it inside `with_transaction` and rolls
    /// back on error.
    pub(super) fn deploy_tao_into_basket(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        tao: u64,
    ) -> Result<(u64, u64, Vec<(NetUid, AlphaBalance, u64)>), DispatchError> {
        let escrow = Self::get_beta_escrow_account_id();
        let valued_holdings = Self::try_valued_basket_holdings(hotkey)?;
        let nav_before: u64 = valued_holdings
            .iter()
            .fold(0u64, |nav, (_, _, value)| nav.saturating_add(*value));
        let split = Self::basket_deployment_split(&valued_holdings)?;
        let weight_sum: u64 = split
            .iter()
            .fold(0u64, |sum, (_, weight)| sum.saturating_add(*weight));

        let mut spent: u64 = 0;
        let last_idx = split.len().saturating_sub(1);
        for (i, (dest_netuid, weight)) in split.iter().enumerate() {
            // Last slot absorbs the rounding remainder so Σ tao_s == tao exactly.
            let tao_s: u64 = if i == last_idx {
                tao.saturating_sub(spent)
            } else {
                Self::mul_div_u64(tao, *weight, weight_sum)
            };
            ensure!(tao_s > 0, Error::<T>::AmountTooLow);
            spent = spent.saturating_add(tao_s);

            // Physically move the staker's TAO to the destination subnet account.
            let transferred = Self::transfer_tao_to_subnet(*dest_netuid, coldkey, tao_s.into())?;
            ensure!(
                transferred == TaoBalance::from(tao_s),
                Error::<T>::InsufficientTaoBalance
            );

            if dest_netuid.is_root() {
                Self::credit_root_slot(hotkey, &escrow, tao_s.into());
                continue;
            }
            let (bought, paid_in) =
                Self::swap_basket_tao_for_alpha_chunks(*dest_netuid, tao_s.into())?;
            ensure!(!bought.is_zero(), Error::<T>::AmountTooLow);
            // Record the buy as protocol inflow (TAO entered the pool, fee excluded).
            Self::flow_buy(*dest_netuid, paid_in);
            Self::record_protocol_inflow(*dest_netuid, paid_in);
            // Settle pre-buy, then grow live total before the credit (no retroactive unlock).
            Self::note_basket_holding_increase(hotkey, *dest_netuid, bought.to_u64());
            Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey,
                &escrow,
                *dest_netuid,
                bought,
            );
        }

        let nav_after = Self::try_get_validator_basket_nav_tao(hotkey)?;
        Ok((
            nav_before,
            nav_after.saturating_sub(nav_before),
            valued_holdings,
        ))
    }

    /// Stakes `tao` from `coldkey`'s free balance directly into a root-registered
    /// validator's basket. The TAO enters by the fund's *current holdings*: it is split
    /// across them pro-rata by realizable value (each holding's share of NAV) and buys each
    /// one, so the deposit acquires exactly the exposure the fund already has (see
    /// [`Self::basket_deployment_split`] for why anything else is exploitable). A fund with
    /// no holdings holds its first deposit as the root (TAO cash) slot at NAV. Inflows never
    /// change a fund's composition; only the validator does, deliberately, with
    /// [`Self::do_swap_basket`].
    ///
    /// The resulting fund shares are credited to the staker through their signed claimed
    /// watermark — `owed = rate * root_stake - claimed`, so a negative watermark credit is
    /// an unconditional share grant that needs no root stake and survives stake-change
    /// rebasing (which is additive).
    ///
    /// Shares are priced at the pre-buy realizable NAV, then capped by the smallest fraction
    /// of any existing holding that the deposit actually acquired. The cap is the economic
    /// invariant required by proportional-alpha redemption: an immediate claim cannot sell
    /// more units of any holding than the deposit bought. Any acquisition beyond that common
    /// fraction remains in the fund for existing holders. Unlike dividend deposits there is no
    /// attribution split among root stakers. `BasketRate` is untouched — direct shares buy fund
    /// exposure, they do not change any staker's dividend accrual.
    pub fn do_stake_into_basket(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        tao: TaoBalance,
    ) -> Result<Weight, DispatchError> {
        Self::do_stake_into_basket_tracked(coldkey, hotkey, tao).map_err(|(_, err)| err)
    }

    /// The read-only preconditions of `stake_into_basket`: seed idle, hotkey exists and is
    /// on root, the caller's `StakingHotkeys` can grow, amount at least the minimum, and
    /// the caller can pay. Nothing is written before they pass, so a deposit refused here
    /// is charged [`Self::stake_into_basket_precheck_weight`] only.
    pub(crate) fn check_stake_into_basket(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        tao: TaoBalance,
    ) -> Result<(), Error<T>> {
        Self::ensure_beta_basket_seed_idle()?;
        ensure!(
            Self::hotkey_account_exists(hotkey),
            Error::<T>::HotKeyAccountNotExists
        );
        // Direct deposits open per-(caller, validator) entitlement state. Restricting
        // the target to a live root uid caps the validator axis at MaxAllowedUids on
        // root, the same bound as a normal root-stake position.
        ensure!(
            Self::is_hotkey_registered_on_network(NetUid::ROOT, hotkey),
            Error::<T>::HotKeyNotRegisteredInSubNet
        );
        // A deposit registers the validator in the caller's `StakingHotkeys` (claims walk it).
        Self::ensure_staking_hotkeys_can_grow(coldkey, hotkey)?;
        ensure!(tao >= DefaultMinStake::<T>::get(), Error::<T>::AmountTooLow);
        ensure!(
            Self::can_remove_balance_from_coldkey_account(coldkey, tao.into()),
            Error::<T>::NotEnoughBalanceToStake
        );
        Ok(())
    }

    /// Reads [`Self::check_stake_into_basket`] performs at most: the seed state, the
    /// hotkey owner, root membership, the caller's `StakingHotkeys`, the minimum stake,
    /// and the caller's account.
    pub fn stake_into_basket_precheck_weight() -> Weight {
        T::DbWeight::get().reads(8)
    }

    /// [`Self::do_stake_into_basket`] that also reports the weight of the work a failed
    /// deposit did — its pre-checks, or the flush and the rolled-back deployment — so the
    /// dispatcher charges that instead of the declared 256-slot envelope.
    pub fn do_stake_into_basket_tracked(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        tao: TaoBalance,
    ) -> Result<Weight, (Weight, DispatchError)> {
        let precheck = Self::stake_into_basket_precheck_weight();
        Self::check_stake_into_basket(&coldkey, &hotkey, tao)
            .map_err(|err| (precheck, err.into()))?;
        // Settle material credits or snapshot their alpha ownership before changing
        // the fund or its escrow root stake.
        let (flush_work, _, completed) = Self::flush_basket_deposits_for_hotkey(&hotkey);
        let flush_weight = Self::basket_flush_weight(flush_work);
        if !completed {
            return Err((
                precheck.saturating_add(flush_weight),
                Error::<T>::BasketDepositPending.into(),
            ));
        }

        // The deployment slots are the holdings the deposit mirrors, or the single root
        // cash slot that opens an empty fund. Each slot can add at most one new holding, so
        // pre-deploy holdings plus the slot count bounds the holdings the two NAV
        // valuations will sweep.
        let holdings = Self::get_basket_holdings(&hotkey);
        let num_slots = (holdings.len() as u64).max(1);
        let num_holdings = (holdings.len() as u64).saturating_add(num_slots);
        // A rolled-back deployment still valued the fund and bought up to every slot
        // before failing; charge the whole deployment over the real counts.
        let failed_weight = Self::stake_into_basket_weight(num_slots, num_holdings)
            .saturating_add(flush_weight)
            .saturating_add(precheck);

        with_transaction(
            || match Self::try_stake_into_basket(&coldkey, &hotkey, tao, &holdings) {
                Ok(()) => TransactionOutcome::Commit(Ok(())),
                Err(err) => TransactionOutcome::Rollback(Err(err)),
            },
        )
        .map_err(|err| (failed_weight, err))?;

        // A fund's very first successful mint stamps its frozen display baseline
        // (index splice). No-op (one read) for every later deposit.
        let stamp_work = Self::stamp_beta_baseline_if_new(&hotkey);

        Ok(
            Self::stake_into_basket_weight(num_slots, num_holdings.saturating_add(stamp_work))
                .saturating_add(flush_weight),
        )
    }

    /// Transactional body of [`Self::do_stake_into_basket`]; any error rolls the whole
    /// deposit back, including the balance transfers.
    fn try_stake_into_basket(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        tao: TaoBalance,
        holdings_before: &[(NetUid, AlphaBalance)],
    ) -> DispatchResult {
        let shares_outstanding: u64 = BasketShares::<T>::get(hotkey);

        // Deploy the staker's TAO across the basket by its current holdings. Price the
        // result by its ΔNAV, then apply the per-holding quantity bound below.
        let (nav_before, value_added, valued_before) =
            Self::deploy_tao_into_basket(hotkey, coldkey, tao.to_u64())?;

        let nav_priced_shares: u64 =
            Self::basket_shares_for_value(value_added, nav_before, shares_outstanding);
        // Full-liquidation NAV is nonlinear: allocating TAO by holding value does not
        // necessarily buy the same asset fraction in every pool. Redemption, however, takes
        // the same share fraction of every holding. Bound the mint by the least-covered
        // holding so an immediate redemption cannot sell more units than this deposit added:
        //
        //     minted / P <= added_i / held_i
        //
        // which is equivalent to the post-mint redemption condition
        // `minted / (P + minted) * (held_i + added_i) <= added_i`.
        //
        // Rows the mirror left out because they realize nothing (see
        // `basket_deployment_split`) carry no value the new shares could redeem, so they
        // do not bound the mint.
        let shares = if holdings_before.is_empty() || shares_outstanding == 0 {
            nav_priced_shares
        } else {
            let escrow = Self::get_beta_escrow_account_id();
            valued_before
                .iter()
                .filter(|(_, _, value)| *value > 0)
                .fold(nav_priced_shares, |covered, (netuid, held_before, _)| {
                    let held_after =
                        Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, &escrow, *netuid)
                            .to_u64();
                    let added = held_after.saturating_sub(held_before.to_u64());
                    covered.min(Self::mul_div_u64(
                        added,
                        shares_outstanding,
                        held_before.to_u64(),
                    ))
                })
        };
        ensure!(shares > 0, Error::<T>::AmountTooLow);

        // `nav_before == 0` with outstanding shares means `basket_shares_for_value`
        // took its dust-revival branch: this par mint starts a new fund life, so the
        // previous life's display baseline/TWR must not describe it.
        if nav_before == 0 && shares_outstanding > 0 {
            Self::retire_beta_display_state(hotkey);
        }

        BasketShares::<T>::mutate(hotkey, |p| *p = p.saturating_add(shares));
        Self::grant_basket_shares(hotkey, coldkey, shares);
        BasketDepositedTao::<T>::mutate(hotkey, |total| {
            *total = total.saturating_add(value_added.into())
        });

        // Make sure claims (which walk `StakingHotkeys`) can find this position.
        let mut staking_hotkeys = StakingHotkeys::<T>::get(coldkey);
        if !staking_hotkeys.contains(hotkey) {
            staking_hotkeys.push(hotkey.clone());
            StakingHotkeys::<T>::insert(coldkey, staking_hotkeys);
        }
        Self::maybe_add_coldkey_index(coldkey);

        Self::deposit_event(Event::BasketStakedIn {
            hotkey: hotkey.clone(),
            coldkey: coldkey.clone(),
            tao,
            value: value_added.into(),
            shares,
        });

        Ok(())
    }

    /// Actual weight of a `stake_into_basket` call that deployed across `num_slots`
    /// deployment slots (the mirrored holdings, or the root cash slot of an empty fund) with
    /// `num_holdings` basket holdings. Per slot: a balance transfer to the subnet
    /// account, a swap, the escrow stake write, and protocol-flow bookkeeping. Per holding:
    /// two `sim_swap` valuations (the `nav_before` / `nav_after` sweeps), plus one stake-position
    /// lookup to verify the quantity acquired for direct-deposit share issuance.
    pub fn stake_into_basket_weight(num_slots: u64, num_holdings: u64) -> Weight {
        Weight::from_parts(25_000_000, 4000)
            .saturating_add(T::DbWeight::get().reads(6_u64))
            .saturating_add(T::DbWeight::get().writes(5_u64))
            .saturating_mul(num_slots.max(1))
            .saturating_add(Self::basket_nav_sweep_weight(num_holdings))
            .saturating_add(T::DbWeight::get().reads(num_holdings.saturating_mul(5_u64)))
            .saturating_add(T::DbWeight::get().reads_writes(8_u64, 6_u64))
    }

    /// Worst-case pre-dispatch weight of `stake_into_basket`: deployment and NAV work at the
    /// holding cap plus aggregate pending-dividend settlement. Runtime calls use the
    /// hotkey-specific variant below and refund to actual post-dispatch work.
    pub fn stake_into_basket_declared_weight() -> Weight {
        Self::stake_into_basket_weight(MAX_BASKET_ROWS, MAX_BASKET_ROWS)
            .saturating_add(Self::basket_flush_weight_bound())
    }

    /// Call-specific envelope: the deployment stays capped at the holding bound, while the
    /// pending-dividend term is sized from this fund's actual queue and holdings.
    pub fn stake_into_basket_declared_weight_for(hotkey: &T::AccountId) -> Weight {
        Self::stake_into_basket_weight(MAX_BASKET_ROWS, MAX_BASKET_ROWS)
            .saturating_add(Self::root_pending_dividend_weight_for(hotkey, true))
    }

    /// Weight of one realizable-NAV sweep over `num_holdings` escrow rows: one sim-swap
    /// valuation plus reads per row. Shared by every basket path that values the fund.
    pub fn basket_nav_sweep_weight(num_holdings: u64) -> Weight {
        Weight::from_parts(10_000_000, 1000)
            .saturating_add(T::DbWeight::get().reads(4_u64))
            .saturating_mul(num_holdings.max(1))
    }

    /// A staker's gross *fund-share* entitlement on a validator: `BasketRate * root_stake`.
    /// Shares, not TAO — convert with `basket_payout_from` / `get_basket_payout_tao`.
    pub fn get_basket_claimable_shares(hotkey: &T::AccountId, coldkey: &T::AccountId) -> I96F32 {
        let root_stake: I96F32 = I96F32::saturating_from_num(
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, NetUid::ROOT),
        );
        BasketRate::<T>::get(hotkey).saturating_mul(root_stake)
    }

    fn get_basket_owed_shares_float(hotkey: &T::AccountId, coldkey: &T::AccountId) -> I96F32 {
        let claimable = Self::get_basket_claimable_shares(hotkey, coldkey);

        // Subtract the already-claimed watermark (signed: unstake rebasing can push it below
        // zero) to avoid over- or under-claiming.
        let claimed: I96F32 = I96F32::saturating_from_num(
            BasketClaimed::<T>::get(hotkey, coldkey)
                .saturating_add(Self::deferred_claimed_correction(hotkey, coldkey)),
        );

        claimable.saturating_sub(claimed)
    }

    /// A staker's net owed *fund shares* on a validator (floored at zero). Shares, not TAO.
    pub fn get_basket_owed_shares(hotkey: &T::AccountId, coldkey: &T::AccountId) -> u64 {
        let owed = Self::get_basket_owed_shares_float(hotkey, coldkey);
        if owed.is_negative() {
            0
        } else {
            owed.saturating_to_num::<u64>()
        }
    }

    /// Claims (redeems) a staker's share of a validator's basket.
    ///
    /// Redemption is fund-level and NAV-proportional: the staker's owed shares define a
    /// fraction `f = owed / P` of the fund's full-liquidation NAV. Exactly that fraction of
    /// every holding's alpha is removed and sold, but the claimant receives at most `f` of
    /// that holding's pre-sale realizable value. A concave AMM curve makes selling `f` of a
    /// holding realize more than `f` of the proceeds from selling the whole holding; that
    /// surplus is retained in the fund's root (TAO cash) slot for the remaining shareholders.
    /// The root-slot portion is reassigned directly because it is already TAO. A holding on a
    /// terminally shallow pool is removed as an explicit pro-rata write-off instead of aborting
    /// healthy slots; unknown swap or accounting errors still roll back the claim.
    ///
    /// Before redeeming, the fund's dust holdings (subnet rows realizably below the claim
    /// threshold) are consolidated into its root slot (see
    /// [`Self::consolidate_dust_basket_holdings`]); consolidation commits even when the
    /// redemption below no-ops or rolls back, so stale holding rows — and with them every
    /// staker's per-row claim weight — decay instead of persisting forever.
    ///
    /// Dust rows are not redeemed. A subnet row is skipped for this claim when the fund's
    /// whole holding on it is worth less than `min(`[`BasketClaimRowDustCapTao`]`,
    /// `[`BasketClaimRowDustBps`]` × anchored NAV)`, or the claimant's pro-rata slice of it
    /// is worth less than [`BasketClaimSliceDustTao`] — and, whichever rule matched, only if
    /// that slice is worth at most [`BasketClaimForfeitCapTao`]. All three are read at the
    /// anchored mark ([`Self::anchored_basket_holding_value`]: the live quote capped at the
    /// fast-EMA anchor `swap_basket` already uses). A skipped row is neither sold nor paid.
    /// The claim still burns the whole entitlement, so the claimant's slice of a skipped row
    /// stays in the fund for the remaining holders (`BasketClaimDustSkipped` reports an
    /// estimate). Hard guarantee: no single skipped slice exceeds the forfeit cap at the
    /// anchored mark; its live value can exceed the anchor only by the anchor gap (a 2 h
    /// EMA's lag). No price enters the share accounting: the mark only decides *whether* a
    /// slice is sold, never how many shares a claim burns or what anyone else is owed, so
    /// there is nothing to pump.
    /// The root cash slot (TAO 1:1, no swap) and terminal write-offs are never skipped, and
    /// a claimant redeeming the whole fund skips nothing — there is nobody left to hold the
    /// rest. Zero thresholds turn the skip off.
    ///
    /// Returns a [`RootClaimOutcome`]: the TAO realized (zero for every no-op path) plus
    /// the work counters the dispatcher charges weight from.
    pub fn root_claim_for_hotkey(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        ignore_minimum_condition: bool,
    ) -> Result<RootClaimOutcome, DispatchError> {
        let mut outcome = RootClaimOutcome::default();
        Self::root_claim_for_hotkey_into(hotkey, coldkey, ignore_minimum_condition, &mut outcome)?;
        Ok(outcome)
    }

    /// Whether a basket claim with `estimated_payout` clears the redemption gate shared by
    /// `root_claim_for_hotkey_into` and `preview_basket_claim`.
    pub(crate) fn basket_claim_redeems(
        estimated_payout: u64,
        has_terminal_garbage: bool,
        ignore_minimum_condition: bool,
    ) -> bool {
        has_terminal_garbage
            || (estimated_payout > 0
                && (ignore_minimum_condition
                    || I96F32::saturating_from_num(estimated_payout)
                        >= RootClaimableThreshold::<T>::get(NetUid::ROOT)))
    }

    /// [`Self::root_claim_for_hotkey`] writing its work counters into `outcome` as it goes,
    /// so a claim that fails still reports the flush, scan and swaps it performed.
    fn root_claim_for_hotkey_into(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        ignore_minimum_condition: bool,
        outcome: &mut RootClaimOutcome,
    ) -> DispatchResult {
        // Settle queued dividend credits before redemption against the fund's full, current
        // state. The price-band guard protects synchronous settlement; its actual work is
        // priced into the outcome.
        let (flush_work, _, flush_completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
        outcome.flush = flush_work;
        Self::settle_deferred_debts(hotkey, coldkey)?;
        ensure!(flush_completed, Error::<T>::BasketDepositPending);
        let (deferred_tao, _, deferred_rows) =
            Self::claim_deferred_dividends(hotkey, coldkey, ignore_minimum_condition)?;
        outcome.tao = deferred_tao;
        outcome.realized = outcome.realized.saturating_add(deferred_rows);
        outcome.rows = outcome.rows.saturating_add(deferred_rows);

        let owed_shares: u64 = Self::get_basket_owed_shares(hotkey, coldkey);
        if owed_shares == 0 {
            return Ok(()); // no-op
        }
        // A successful claim establishes or grows root stake. Do not let that new claimant
        // base participate in dividend credits earned before this claim but deferred by a
        // transient valuation failure.
        ensure!(flush_completed, Error::<T>::BasketDepositPending);
        // A retained root-swap credit is discoverable without a staking-list entry.
        // Redeeming it establishes root stake, so the caller's overall cap applies.
        Self::ensure_staking_hotkeys_can_grow(coldkey, hotkey)?;

        let shares_total: u64 = BasketShares::<T>::get(hotkey);
        // Nothing realizable yet (fund drained); leave the watermark untouched so the claim can
        // pay out once the fund has value again.
        if shares_total == 0 {
            return Ok(());
        }
        // A claim can never redeem more than the outstanding fund.
        let owed_shares = owed_shares.min(shares_total);

        // Consolidate dust holdings first, outside the redemption transaction, so the
        // cleanup sticks regardless of how the claim itself resolves.
        outcome.swept = Self::consolidate_dust_basket_holdings(hotkey);

        // Count the rows before valuing them: a valuation that fails mid-way (an unknown
        // swap error on one pool) still scanned every row up to it, and the refund on that
        // failure must charge the scan, not report zero rows.
        let holdings = Self::get_basket_holdings(hotkey);
        outcome.rows = outcome
            .rows
            .saturating_add(u32::try_from(holdings.len()).unwrap_or(u32::MAX));
        let valued_holdings = Self::plan_basket_claim_rows(holdings, owed_shares, shares_total)?;

        let has_terminal_garbage = valued_holdings
            .iter()
            .any(|row| row.terminal_garbage && !NetworksAdded::<T>::get(row.netuid));
        // Threshold check against the payout the claim can actually make: the owed fraction
        // of the redeemed (non-dust) rows' realizable value. A claim that would sell nothing
        // is a no-op that burns nothing.
        let redeemable_nav: u64 = valued_holdings
            .iter()
            .filter(|row| !row.dust)
            .fold(0u64, |acc, row| acc.saturating_add(row.value));
        let estimated_payout: u64 =
            Self::basket_payout_from(owed_shares, redeemable_nav, shares_total);
        if !Self::basket_claim_redeems(
            estimated_payout,
            has_terminal_garbage,
            ignore_minimum_condition,
        ) {
            log::debug!(
                "root claim skipped (below threshold): payout={estimated_payout:?} h={hotkey:?} c={coldkey:?}"
            );
            return Ok(()); // no-op
        }

        Self::execute_basket_redemption(
            hotkey,
            coldkey,
            BasketShareSlice {
                to_burn: owed_shares,
                owed: owed_shares,
                total: shares_total,
            },
            &valued_holdings,
            BasketPayout::RootStake,
            outcome,
        )
        .map(|_| ())
    }

    /// Redeems `slice.to_burn` (out of `slice.owed` and `slice.total`) across `valued_holdings`,
    /// settling realized TAO according to `payout`. Shared by `claim_root*` (`RootStake`) and
    /// `redeem_basket` (`FreeBalance`). Returns `(gross_tao, forfeited_tao_est, dust_rows)`.
    fn execute_basket_redemption(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        slice: BasketShareSlice,
        valued_holdings: &[ValuedHolding],
        payout: BasketPayout,
        outcome: &mut RootClaimOutcome,
    ) -> Result<(u64, u64, u32), DispatchError> {
        let shares_to_burn = slice.to_burn;
        let owed_shares = slice.owed;
        let shares_total = slice.total;
        let escrow = Self::get_beta_escrow_account_id();

        // Redeemed slots are counted outside the transaction: a rolled-back redemption
        // still executed its swaps, so the work is charged either way.
        let realized = &mut outcome.realized;
        let (redeemed_tao, gross_tao, forfeited_est, dust_rows) = with_transaction(|| {
            // TAO realized for the claimant, split by source: `root_slot_tao` leaves escrow's
            // root stake (already counted in root reserves), while `claimant_swapped_tao` comes
            // from subnet alpha sells that landed in the root subnet account without touching
            // root reserves yet.
            let mut root_slot_tao: u64 = 0;
            let mut claimant_swapped_tao: u64 = 0;
            let mut retained_swapped_tao: u64 = 0;
            let mut written_off: u32 = 0;
            let mut gross_tao: u64 = 0;
            let mut forfeited_est: u64 = 0;
            let mut dust_rows: u32 = 0;

            for ValuedHolding {
                netuid,
                alpha: slot_alpha,
                value: slot_value,
                terminal_garbage,
                dust,
                ..
            } in valued_holdings.iter()
            {
                let slot_entitlement =
                    Self::basket_payout_from(shares_to_burn, *slot_value, shares_total);
                gross_tao = gross_tao.saturating_add(slot_entitlement);
                // A dust row is left whole in the fund: no sale, no payout, no stake write.
                if *dust {
                    dust_rows = dust_rows.saturating_add(1);
                    forfeited_est = forfeited_est.saturating_add(slot_entitlement);
                    continue;
                }
                // This holder's pro-rata slice of the holding: slot_alpha * shares_to_burn / P.
                let proportional_take =
                    Self::mul_div_u64(slot_alpha.to_u64(), shares_to_burn, shares_total);
                // A high-value alpha row can owe at least one rao even when its proportional
                // alpha slice floors to zero. Sell one atomic alpha unit, pay no more than the
                // marked entitlement below, and retain the sale surplus as fund root cash.
                // Root is already denominated in rao, so take == entitlement there; terminal
                // rows have no realizable entitlement and keep the ordinary floor.
                let take = if proportional_take == 0
                    && slot_entitlement > 0
                    && !netuid.is_root()
                    && !terminal_garbage
                {
                    1
                } else {
                    proportional_take
                };
                if take == 0 {
                    continue;
                }

                *realized = realized.saturating_add(1);

                if netuid.is_root() {
                    let debited = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                        hotkey,
                        &escrow,
                        *netuid,
                        take.into(),
                    );
                    if !debited.is_zero() {
                        // Root slot: already TAO (1:1), reassigned or transferred out below.
                        root_slot_tao = root_slot_tao.saturating_add(debited.to_u64());
                    }
                    continue;
                }

                if *terminal_garbage {
                    let debited = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                        hotkey,
                        &escrow,
                        *netuid,
                        take.into(),
                    );
                    if !debited.is_zero() {
                        Self::note_basket_holding_decrease(hotkey, *netuid, debited.to_u64());
                        Self::write_off_basket_alpha(hotkey, *netuid, debited);
                        written_off = written_off.saturating_add(1);
                    }
                    continue;
                }

                // Debit and sell the slice inside a per-holding storage layer so a live
                // zero-output/zero-consumed fill rolls back cleanly without round-tripping
                // escrow through the share pool.
                let outcome: Result<Option<(TaoBalance, bool)>, DispatchError> =
                    with_transaction(|| {
                        let debited = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                            hotkey,
                            &escrow,
                            *netuid,
                            take.into(),
                        );
                        if debited.is_zero() {
                            return TransactionOutcome::Rollback(Ok(None));
                        }
                        Self::note_basket_holding_decrease(hotkey, *netuid, debited.to_u64());
                        let (tao, unsold) =
                            match Self::sell_basket_alpha_for_root_tao(*netuid, debited) {
                                Ok(res) => res,
                                Err(err)
                                    if T::SwapInterface::classify_failure(&err)
                                        == SwapFailureKind::ZeroOutput =>
                                {
                                    return TransactionOutcome::Rollback(Ok(None));
                                }
                                Err(err) => return TransactionOutcome::Rollback(Err(err)),
                            };
                        let wrote_off =
                            Self::settle_unsold_basket_alpha(hotkey, &escrow, *netuid, unsold);
                        if tao.is_zero() && !wrote_off {
                            return TransactionOutcome::Rollback(Ok(None));
                        }
                        TransactionOutcome::Commit(Ok(Some((tao, wrote_off))))
                    });
                let (tao, wrote_off) = match outcome {
                    Ok(Some(res)) => res,
                    Ok(None) => continue,
                    Err(err) => return TransactionOutcome::Rollback(Err(err)),
                };
                if tao.is_zero() {
                    if wrote_off {
                        written_off = written_off.saturating_add(1);
                    }
                    continue;
                }

                // Record root sell (reduces protocol cost) and the fund's extraction.
                SubnetRootSellTao::<T>::mutate(*netuid, |total| {
                    *total = total.saturating_add(tao);
                });
                Self::record_basket_extraction(hotkey, *netuid, tao);

                // Shares are minted and quoted against full-liquidation NAV. Selling a raw
                // alpha fraction on a concave AMM curve realizes more than the same NAV
                // fraction, so pay only the priced entitlement and retain the surplus as
                // fund cash. Otherwise a permissionless deposit followed by a redemption can
                // extract the difference from earlier holders.
                let realized_tao = tao.to_u64();
                // A final redeemer has no remaining holders to retain a surplus for. Give
                // them every realized rao so no root cash is stranded behind zero shares.
                let claimant_tao = if shares_to_burn == shares_total {
                    realized_tao
                } else {
                    realized_tao.min(slot_entitlement)
                };
                claimant_swapped_tao = claimant_swapped_tao.saturating_add(claimant_tao);
                retained_swapped_tao =
                    retained_swapped_tao.saturating_add(realized_tao.saturating_sub(claimant_tao));
            }

            let total_tao: u64 = root_slot_tao.saturating_add(claimant_swapped_tao);

            if let BasketPayout::FreeBalance(min_tao_out) = payout
                && total_tao < min_tao_out.to_u64()
            {
                return TransactionOutcome::Rollback(Err(Error::<T>::BasketMinOutNotMet.into()));
            }
            // Never burn shares for a zero payout on wallet redemptions (even if a dissolved or
            // terminally shallow holding was written off while healthy holdings were skipped as
            // dust); root claims preserve terminal write-off cleanup when `written_off > 0`.
            if total_tao == 0 {
                match payout {
                    BasketPayout::FreeBalance(_) => {
                        return TransactionOutcome::Rollback(Err(Error::<T>::AmountTooLow.into()));
                    }
                    BasketPayout::RootStake if written_off == 0 => {
                        return TransactionOutcome::Rollback(Ok((
                            0,
                            gross_tao,
                            forfeited_est,
                            dust_rows,
                        )));
                    }
                    BasketPayout::RootStake => {}
                }
            }

            // The sale surplus still belongs to the fund. It already landed in the root
            // subnet account, so book it into the fund's root cash slot before burning the
            // claimant's shares. Together, the remaining alpha and this cash retain the
            // unclaimed fraction of the pre-sale liquidation NAV (modulo integer floors).
            if retained_swapped_tao > 0 {
                Self::credit_root_slot(hotkey, &escrow, retained_swapped_tao.into());
            }

            match payout {
                BasketPayout::RootStake => {
                    // Stake the redeemed TAO on root for the staker. Only sold TAO is new on root;
                    // the root-slot portion was already counted in the root reserves.
                    if total_tao > 0 {
                        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                            hotkey,
                            coldkey,
                            NetUid::ROOT,
                            total_tao.into(),
                        );
                    }
                    if claimant_swapped_tao > 0 {
                        Self::credit_root_reserves(claimant_swapped_tao.into());
                    }

                    // Claimed root stake must start (or refresh) the unlock hold, same as a
                    // direct add_stake on root — otherwise JIT snipers can deposit → epoch →
                    // claim → immediate remove_stake.
                    if total_tao > 0 {
                        Self::touch_root_stake_age(coldkey, hotkey);
                    }

                    // The staker's root stake just grew; rebase their claimed watermark so the new
                    // stake does not retroactively inflate their claimable.
                    if total_tao > 0
                        && let Err(error) =
                            Self::add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
                                hotkey, coldkey, total_tao,
                            )
                    {
                        return TransactionOutcome::Rollback(Err(error));
                    }
                }
                BasketPayout::FreeBalance(_) => {
                    // `root_slot_tao` is leaving root reserves; `claimant_swapped_tao` landed in
                    // the root subnet account without touching root reserves. Both transfer out
                    // to the caller's free balance in one transfer.
                    if root_slot_tao > 0 {
                        Self::debit_root_reserves(root_slot_tao.into());
                    }
                    if total_tao > 0
                        && let Err(error) =
                            Self::transfer_tao_from_subnet(NetUid::ROOT, coldkey, total_tao.into())
                    {
                        return TransactionOutcome::Rollback(Err(error));
                    }
                }
            }

            // Burn the selected shares once this redemption realized value (or wrote off
            // terminal garbage). Holder redemptions are not clamped by sell allowance.
            let remaining = BasketShares::<T>::mutate(hotkey, |p| {
                *p = p.saturating_sub(shares_to_burn);
                *p
            });
            if remaining == 0 {
                // This fund life just ended; retire its display baseline/TWR so a
                // future revival stamps fresh instead of inheriting a stale splice.
                Self::retire_beta_display_state(hotkey);
            }
            let new_claimed = BasketClaimed::<T>::mutate_exists(hotkey, coldkey, |slot| {
                let next = slot.unwrap_or(0).saturating_add(i128::from(shares_to_burn));
                *slot = (next != 0).then_some(next);
                next
            });
            if new_claimed >= 0
                && !DeferredBasketDebts::<T>::contains_key(hotkey, coldkey)
                && DeferredBasketCashClaimed::<T>::get(hotkey, coldkey) >= 0
            {
                HotkeySwapBasketCredits::<T>::remove(coldkey, hotkey);
            }
            BasketRedeemedTao::<T>::mutate(hotkey, |total| {
                *total = total.saturating_add(total_tao.into())
            });

            if dust_rows > 0 {
                Self::deposit_event(Event::BasketClaimDustSkipped {
                    hotkey: hotkey.clone(),
                    coldkey: coldkey.clone(),
                    rows: dust_rows,
                    forfeited_tao_est: forfeited_est.into(),
                });
            }
            match payout {
                BasketPayout::RootStake => {
                    Self::deposit_event(Event::BasketClaimed {
                        hotkey: hotkey.clone(),
                        coldkey: coldkey.clone(),
                        tao: total_tao.into(),
                    });
                }
                BasketPayout::FreeBalance(_) => {
                    Self::deposit_event(Event::BasketRedeemed {
                        hotkey: hotkey.clone(),
                        coldkey: coldkey.clone(),
                        shares: shares_to_burn,
                        tao: total_tao.into(),
                        remaining_shares: owed_shares.saturating_sub(shares_to_burn),
                    });
                }
            }

            TransactionOutcome::Commit(Ok::<(u64, u64, u64, u32), DispatchError>((
                total_tao,
                gross_tao,
                forfeited_est,
                dust_rows,
            )))
        })?;
        outcome.tao = outcome.tao.saturating_add(redeemed_tao);

        Ok((gross_tao, forfeited_est, dust_rows))
    }

    /// Every row of `hotkey`'s fund as a claim of `owed_shares` out of `shares_total` would
    /// see it: pre-sale realizable quote, anchored value, terminal flag, and whether the claim
    /// skips it as dust. Shared by the claim itself and the claim preview view, so the SDK
    /// never re-implements the dust rules.
    ///
    /// Keep each slot's pre-sale value as well as the total: redemption caps every slot
    /// independently at the same NAV fraction. Without that cap, selling a raw alpha
    /// fraction on a concave AMM curve overpays the first redeemer and transfers the loss to
    /// the remaining shareholders.
    ///
    /// Dust rows are decided at the anchored mark (realizable capped at the fast-EMA value
    /// of the alpha, so a same-block pump cannot lift a row out of the dust band and a young
    /// subnet is not written down to a months-slow EMA), against a row floor that scales
    /// with the fund's anchored NAV. A claimant taking the whole fund skips nothing.
    pub(crate) fn plan_basket_claim(
        hotkey: &T::AccountId,
        owed_shares: u64,
        shares_total: u64,
    ) -> Result<Vec<ValuedHolding>, DispatchError> {
        Self::plan_basket_claim_rows(Self::get_basket_holdings(hotkey), owed_shares, shares_total)
    }

    /// [`Self::plan_basket_claim`] over an already-read set of holdings.
    fn plan_basket_claim_rows(
        holdings: Vec<(NetUid, AlphaBalance)>,
        owed_shares: u64,
        shares_total: u64,
    ) -> Result<Vec<ValuedHolding>, DispatchError> {
        let mut valued_holdings: Vec<ValuedHolding> = Vec::new();
        let mut anchored_nav: u64 = 0;
        for (netuid, alpha) in holdings {
            let (value, terminal_garbage) =
                match Self::try_realizable_tao_for_alpha(netuid, alpha.to_u64())? {
                    Some(value) => (value, false),
                    None => (0, true),
                };
            let anchored = Self::anchored_basket_holding_value(netuid, alpha.to_u64(), value);
            anchored_nav = anchored_nav.saturating_add(anchored);
            valued_holdings.push(ValuedHolding {
                netuid,
                alpha,
                value,
                anchored,
                terminal_garbage,
                dust: false,
            });
        }
        if owed_shares < shares_total {
            let row_dust = Self::basket_claim_row_dust_floor(anchored_nav);
            let slice_dust: u64 = BasketClaimSliceDustTao::<T>::get();
            let forfeit_cap: u64 = BasketClaimForfeitCapTao::<T>::get();
            for row in valued_holdings.iter_mut() {
                row.dust = !row.netuid.is_root()
                    && !row.terminal_garbage
                    && Self::basket_row_is_claim_dust(
                        row.anchored,
                        owed_shares,
                        shares_total,
                        row_dust,
                        slice_dust,
                        forfeit_cap,
                    );
            }
        }
        Ok(valued_holdings)
    }

    /// The anchored mark of `alpha` on `netuid` given its `realizable` quote:
    /// `min(realizable, alpha × fast EMA)`, the fast anchor ([`SubnetFastMovingPrice`], 2 h
    /// half-life, seeded at spot) that `swap_basket` already bounds its prices with. Nothing
    /// inside a block can move it, and it follows a young or rallying subnet within hours —
    /// unlike the slow (monthly) EMA behind [`Self::guarded_basket_holding_value`], which
    /// starts near zero for a new subnet and would mark its rows as worthless for months.
    /// Falls back to the slow-guarded mark while the fast series is unseeded. Root cash is
    /// TAO 1:1 and passes through.
    pub fn anchored_basket_holding_value(netuid: NetUid, alpha: u64, realizable: u64) -> u64 {
        if netuid.is_root() {
            return realizable;
        }
        match SubnetFastMovingPrice::<T>::get(netuid) {
            Some(fast) => realizable.min(
                fast.saturating_mul(U64F64::saturating_from_num(alpha))
                    .saturating_to_num::<u64>(),
            ),
            None => Self::guarded_basket_holding_value(netuid, alpha, realizable),
        }
    }

    /// The row-dust floor of a claim on a fund whose anchored NAV is `anchored_nav`:
    /// `min(`[`BasketClaimRowDustCapTao`]`, `[`BasketClaimRowDustBps`]` × anchored_nav)`.
    /// Relative so a small fund's rows are judged against its own size, capped so a large
    /// fund never skips a row worth more than the cap. Zero when either knob is zero.
    pub fn basket_claim_row_dust_floor(anchored_nav: u64) -> u64 {
        let cap: u64 = BasketClaimRowDustCapTao::<T>::get();
        let bps: u64 = u64::from(BasketClaimRowDustBps::<T>::get());
        cap.min(Self::mul_div_u64(anchored_nav, bps, 10_000))
    }

    /// Whether a claim of `owed_shares` out of `shares_total` leaves a row worth `anchored`
    /// (at [`Self::anchored_basket_holding_value`]) in the fund as dust: the whole row is
    /// worth less than `row_dust`, or the claimant's pro-rata slice of it is worth less than
    /// `slice_dust` — **and** that slice is worth at most `forfeit_cap`, whichever rule
    /// matched. The cap is the hard bound on what one skipped slice can leave in the fund:
    /// a claimant with a large slice of a small row sells it as before. Zero thresholds never
    /// match; a zero cap turns every skip off, including for slices whose anchored value
    /// rounds to zero. Callers exclude the root cash slot and terminal write-offs.
    pub fn basket_row_is_claim_dust(
        anchored: u64,
        owed_shares: u64,
        shares_total: u64,
        row_dust: u64,
        slice_dust: u64,
        forfeit_cap: u64,
    ) -> bool {
        // A zero cap is a hard off-switch: without the explicit check a slice whose anchored
        // value rounds to zero (positive live entitlement, anchor far below it) would pass
        // `slice > 0 == false` and still be skipped.
        if forfeit_cap == 0 {
            return false;
        }
        let slice = Self::basket_payout_from(owed_shares, anchored, shares_total);
        if slice > forfeit_cap {
            return false;
        }
        (row_dust > 0 && anchored < row_dust) || (slice_dust > 0 && slice < slice_dust)
    }

    /// Consolidates a fund's dust holdings into its root (TAO cash) slot: every subnet
    /// holding whose realizable value is below `RootClaimableThreshold` is sold in full and
    /// held as escrow root stake, deleting the holding row. Without this, dust rows live
    /// forever — a claim's pro-rata take floors to zero whenever `slot_alpha < P / owed`, so
    /// tiny holdings are never redeemed, yet every claim charges weight per holding row.
    ///
    /// The rule is keyed off the actual holdings alone, except live-subnet holdings that
    /// currently realize zero or lack a quote (which remain in place without burning). A holding
    /// below the claim threshold is by definition too small to pay any claimant, so nothing
    /// deliberate is lost by cashing it: a position bought with `swap_basket` is at least
    /// `DefaultMinStake` at entry, far above the threshold, and only reaches it after its
    /// value collapses. Nor does the sweep fight the next epoch's accrual — dividend credits
    /// are queue-gated by the same threshold in `flush_basket_deposits_for_hotkey`, so a
    /// swept row only re-forms from a deposit the gate valued at or above the threshold. The
    /// gate marks at spot while this sweep marks realizable, so a just-above-threshold
    /// deposit can still land a row realizably below it and get re-swept next claim; that
    /// churn is bounded by the spot-vs-realizable gap on a threshold-sized amount, not a
    /// treadmill. Without the sweep a fund's holding count only ever grows, and every
    /// deposit's NAV sweep pays a quote per row forever.
    ///
    /// Consolidation is NAV-continuous (minus slippage on a sub-threshold amount) and
    /// touches no shares or watermarks. Best-effort per holding: a failed swap leaves the
    /// row for a later attempt. Returns the number of holdings converted.
    pub(crate) fn consolidate_dust_basket_holdings(hotkey: &T::AccountId) -> u32 {
        let threshold: u64 =
            RootClaimableThreshold::<T>::get(NetUid::ROOT).saturating_to_num::<u64>();
        if threshold == 0 {
            return 0;
        }

        let escrow = Self::get_beta_escrow_account_id();
        let mut swept: u32 = 0;
        for (netuid, alpha) in Self::get_basket_holdings(hotkey) {
            if netuid.is_root() {
                continue;
            }
            match Self::try_realizable_tao_for_alpha_detailed(netuid, alpha.to_u64()) {
                // Convert fully-sellable non-zero sub-threshold holdings, or sub-threshold /
                // terminally illiquid holdings once dissolved (live partial or 0-output rows
                // are skipped before conversion so consolidation never performs uncharged
                // conversion rollbacks).
                Ok(value)
                    if value.map_or(!NetworksAdded::<T>::get(netuid), |(v, fully_sold)| {
                        v < threshold && ((v > 0 && fully_sold) || !NetworksAdded::<T>::get(netuid))
                    }) =>
                {
                    if Self::convert_basket_holding_to_root(hotkey, &escrow, netuid) {
                        swept = swept.saturating_add(1);
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    // Unknown failures remain retryable: do not silently value or delete the
                    // holding as zero.
                    log::warn!("Error valuing basket holding for dust conversion: {err:?}");
                }
            }
        }
        swept
    }

    /// Fixed admission budget for a coldkey-wide claim.
    pub fn root_claim_declared_work() -> u32 {
        crate::MAX_ROOT_CLAIM_WORK
    }

    /// Admission ceiling for [`Pallet::claim_root_with_hotkey`], in claim units. A claim
    /// declares the weight of its own fund; this is the largest fund one claim admits.
    pub fn root_claim_hotkey_declared_work() -> u32 {
        // A network's subnet capacity does not increase its per-extrinsic weight limit.
        // Reserving 1,025 units on testnet makes even empty claims fail CheckWeight.
        crate::MAX_ROOT_CLAIM_HOTKEY_WORK
    }

    /// Weight of a claim over `units` hotkeys-plus-holdings (full claim work plus scan-only
    /// work for every unit) that flushes `flush` queued-deposit work first.
    pub fn root_claim_weight_for_work(units: u32, flush: BasketFlushWork) -> Weight {
        <T as crate::pallet::Config>::WeightInfo::claim_root(
            units.saturating_add(u32::try_from(flush.rows).unwrap_or(u32::MAX)),
        )
        .saturating_add(<T as crate::pallet::Config>::WeightInfo::claim_root_scan(
            units,
        ))
        // Credit-row writes are already represented by the combined claim_root units.
        .saturating_add(Self::basket_flush_weight(BasketFlushWork::new(
            flush.quotes,
            0,
        )))
    }

    /// Holdings and pending credits have independent bounded allowances. A full
    /// 129-row basket must remain claimable even while dividends are queued.
    pub fn root_claim_declared_weight_for(limit: u32) -> Weight {
        Self::root_claim_weight_for_work(limit, Self::basket_pending_work_bound())
    }

    /// Coldkey-wide declared weight for the 256-unit holdings envelope plus pending settlement.
    pub(crate) fn root_claim_declared_weight() -> Weight {
        Self::root_claim_declared_weight_for(Self::root_claim_declared_work())
    }

    /// What sizes a single-hotkey claim on `hotkey`'s fund: its stored escrow rows and its
    /// queued dividend credits. `None` when the fund is above
    /// [`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units.
    ///
    /// In a user transaction the chain counts the fund one time and keeps the count
    /// ([`BasketRowsCountedAt`]). The weight of [`Pallet::claim_root_with_hotkey`] is
    /// computed several times in one transaction, and the claim checks the size once
    /// more. Each of them gets the kept count with one read. The kept count stays a
    /// bound for the whole transaction: the fund's rows and queued credits cannot grow in
    /// a transaction, except through a `swap_basket` buy or a hotkey swap, and a claim
    /// after one of those is refused ([`Self::basket_rows_opened_in_current_transaction`]).
    ///
    /// A hotkey without a fund gets no kept count. A claim can name any account, and a
    /// record for each named account would let a caller grow the state. The count of an
    /// empty fund is only the probe of each map, so each computation makes it again
    /// ([`Self::root_claim_hotkey_sizing_weight`] has those reads).
    ///
    /// Outside a user transaction each call counts the fund, and nothing is written: in
    /// the transaction pool, for a fee quote, and in block hooks. The block executive
    /// also computes the weight of the first transaction of a block there, before it
    /// marks the inherents as applied. That transaction counts the fund once more
    /// ([`crate::ROOT_CLAIM_HOTKEY_COUNTS`]).
    pub fn root_claim_hotkey_work(hotkey: &T::AccountId) -> Option<RootClaimHotkeyWork> {
        let Some((block, index)) = Self::current_transaction() else {
            return Self::count_root_claim_hotkey_work(hotkey);
        };
        if let Some((counted_block, counted_index, work)) = BasketRowsCountedAt::<T>::get(hotkey)
            && (counted_block, counted_index) == (block, index)
        {
            return work;
        }
        let work = Self::count_root_claim_hotkey_work(hotkey);
        if work != Some(RootClaimHotkeyWork::default()) {
            BasketRowsCountedAt::<T>::insert(hotkey, (block, index, work));
        }
        work
    }

    /// Counts the stored escrow rows of `hotkey`'s fund and its queued dividend credits.
    /// `None` when the fund is above [`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units.
    ///
    /// Raw storage rows are counted, so a row that reads as zero is charged
    /// conservatively. The count stops at the first unit above the ceiling, so it reads at
    /// most the ceiling plus one keys of each map.
    fn count_root_claim_hotkey_work(hotkey: &T::AccountId) -> Option<RootClaimHotkeyWork> {
        #[cfg(test)]
        crate::tests::mock::inc_root_claim_fund_counts();
        let ceiling = Self::root_claim_hotkey_declared_work();
        let escrow = Self::get_beta_escrow_account_id();
        let mut work = RootClaimHotkeyWork::default();
        let mut held: BTreeSet<NetUid> = BTreeSet::new();
        if T::LegacyAlphaCompatibility::get() {
            for netuid in Alpha::<T>::iter_key_prefix((hotkey, &escrow)) {
                held.insert(netuid);
                work.rows = work.rows.saturating_add(1);
                if work.units() > ceiling {
                    return None;
                }
            }
        }
        for netuid in AlphaV2::<T>::iter_key_prefix((hotkey, &escrow)) {
            held.insert(netuid);
            work.rows = work.rows.saturating_add(1);
            if work.units() > ceiling {
                return None;
            }
        }
        for netuid in PendingBasketDeposits::<T>::iter_key_prefix(hotkey) {
            work.queued = work.queued.saturating_add(1);
            if !held.contains(&netuid) {
                work.new_rows = work.new_rows.saturating_add(1);
                if work.units() > ceiling {
                    return None;
                }
            }
        }
        Some(work)
    }

    /// Weight bound of a single-hotkey claim over `units` claim units (see
    /// [`RootClaimHotkeyWork::units`]) with `queued` queued dividend credits.
    ///
    /// The post-dispatch weight ([`Self::root_claim_actual_weight`]) has three parts, and
    /// each one is bounded here:
    /// * Rows redeemed or swept, plus the rows the claim values without a sale. Each is a
    ///   fund row, and the fund holds at most `units` rows while the claim runs (`units`
    ///   includes one unit for the root cash slot that a sweep can open).
    /// * Queued credits. The flush charges each credit it attempts as one row, also when
    ///   a shared failure rolls the deposit back. The claimant can then sell its own
    ///   deferred part of each credit that is still queued, and each sale is one more row:
    ///   `2 × queued` rows.
    /// * Quotes of the flush: one for each queued credit scanned, the pre-deposit NAV
    ///   sweep, two for each credit deposited, and the baseline sweep. That is at most
    ///   `4 × queued + 2 × units`, and zero when nothing is queued.
    pub fn root_claim_hotkey_weight_for_work(units: u32, queued: u32) -> Weight {
        let queued = u64::from(queued);
        let quotes = if queued == 0 {
            0
        } else {
            queued
                .saturating_mul(4)
                .saturating_add(u64::from(units).saturating_mul(2))
        };
        Self::root_claim_weight_for_work(
            units,
            BasketFlushWork::new(quotes, queued.saturating_mul(2)),
        )
    }

    /// Storage work that sizes a single-hotkey claim: the counts of the fund, and the
    /// reads that find the kept count again.
    ///
    /// One count ([`Self::count_root_claim_hotkey_work`]) reads each fund row and each
    /// queued credit, and probes the end of each map that it walks: the stake map and the
    /// queue, and the legacy stake map where the runtime still reads it. A transaction
    /// makes at most [`crate::ROOT_CLAIM_HOTKEY_COUNTS`] counts and writes the kept count
    /// one time.
    ///
    /// Each later computation of the weight reads the kept count again, and the claim
    /// reads it and the same-transaction guard
    /// ([`Self::basket_rows_opened_in_current_transaction`]). Only the first read of the
    /// kept count and the read of the guard go to the database. Each later read finds the
    /// value that this transaction wrote, in the storage overlay of the block. Each of
    /// these lookups also reads which transaction runs now
    /// ([`Self::current_transaction`]): three values of the system pallet that the block
    /// wrote itself, so they are in the overlay too. The weight has
    /// [`crate::ROOT_CLAIM_HOTKEY_COUNT_READS`] database reads for these five storage
    /// keys, however often a transaction reads them.
    ///
    /// A hotkey without a fund has no kept count (see [`Self::root_claim_hotkey_work`]).
    /// Each computation of its weight looks for a kept count and probes the end of each
    /// map. The weight has these reads [`crate::ROOT_CLAIM_HOTKEY_COUNT_READS`] times,
    /// and no write.
    ///
    /// The claim declares this weight, and it reports it after dispatch
    /// ([`Pallet::claim_root_with_hotkey`]).
    pub fn root_claim_hotkey_sizing_weight(rows: u32, queued: u32) -> Weight {
        let probes: u64 = if T::LegacyAlphaCompatibility::get() {
            3
        } else {
            2
        };
        if rows == 0 && queued == 0 {
            return T::DbWeight::get().reads(
                u64::from(crate::ROOT_CLAIM_HOTKEY_COUNT_READS)
                    .saturating_mul(probes.saturating_add(1)),
            );
        }
        let count = u64::from(rows)
            .saturating_add(u64::from(queued))
            .saturating_add(probes);
        T::DbWeight::get().reads_writes(
            count
                .saturating_mul(u64::from(crate::ROOT_CLAIM_HOTKEY_COUNTS))
                .saturating_add(u64::from(crate::ROOT_CLAIM_HOTKEY_COUNT_READS)),
            1,
        )
    }

    /// Deferred-dividend debts that `coldkey` holds on `hotkey`'s fund
    /// ([`DeferredBasketDebts`]): at most [`crate::MAX_ROOT_CLAIM_WORK`], the bound of
    /// that map.
    pub fn root_claim_debts(hotkey: &T::AccountId, coldkey: &T::AccountId) -> u32 {
        DeferredBasketDebts::<T>::decode_len(hotkey, coldkey)
            .map_or(0, |debts| u32::try_from(debts).unwrap_or(u32::MAX))
    }

    /// Weight of the debt settlement that starts a claim, for a claimant who holds `debts`
    /// deferred-dividend debts on the validator.
    ///
    /// A debt is the stake-change correction of one deferred dividend credit. It can
    /// outlive that credit: when the credit converts, the debt stays, with a conversion
    /// record ([`DeferredBasketConversions`]), until the next operation of its account.
    /// Thus the fund's rows and queued credits do not bound the debts of a claimant, and
    /// the claimant of the claim benchmark has no debt when the claim starts. The claim
    /// looks up the conversion record of each debt (one read) and settles each debt that
    /// has one (one write). This weight is one read and one write for every debt, and one
    /// read and one write each for the debt map, the share watermark and the cash
    /// watermark.
    pub fn root_claim_debt_settlement_weight(debts: u32) -> Weight {
        if debts == 0 {
            return Weight::zero();
        }
        let accesses = u64::from(debts).saturating_add(3);
        T::DbWeight::get().reads_writes(accesses, accesses)
    }

    /// Debt settlement that every single-hotkey claim declares. The declaration is made
    /// before the claimant is known, so it is the weight for the most debts that one
    /// claimant can hold on one validator.
    pub fn root_claim_debt_settlement_weight_bound() -> Weight {
        Self::root_claim_debt_settlement_weight(crate::MAX_ROOT_CLAIM_WORK)
    }

    /// Smallest weight a single-hotkey claim declares: [`crate::MIN_ROOT_CLAIM_HOTKEY_WORK`]
    /// claim units with as many holdings and queued credits to flush, and the debt
    /// settlement bound. The runtime bills a claim for at most the claim-unit shape, so a
    /// smaller declaration would only change the fee quoted before dispatch.
    pub fn root_claim_hotkey_min_declared_weight() -> Weight {
        let units = crate::MIN_ROOT_CLAIM_HOTKEY_WORK;
        let rows = u64::from(units);
        Self::root_claim_weight_for_work(units, BasketFlushWork::new(rows.saturating_mul(6), rows))
            .saturating_add(Self::root_claim_hotkey_sizing_weight(units, units))
            .saturating_add(Self::root_claim_debt_settlement_weight_bound())
    }

    /// Largest weight a single-hotkey claim declares: a fund at the admission ceiling
    /// ([`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units) with a queued credit for each
    /// of its rows, and the debt settlement bound. A fund above the ceiling also declares
    /// this, and is refused at dispatch after the bounded count.
    pub fn root_claim_hotkey_declared_weight() -> Weight {
        let units = Self::root_claim_hotkey_declared_work();
        let rows = units.saturating_sub(1);
        Self::root_claim_hotkey_weight_for_work(units, rows)
            .saturating_add(Self::root_claim_hotkey_sizing_weight(rows, rows))
            .saturating_add(Self::root_claim_debt_settlement_weight_bound())
    }

    /// Declared weight of [`Pallet::claim_root_with_hotkey`] for `hotkey`: the bound for
    /// the fund's stored rows and queued credits, the reads that count them, and the debt
    /// settlement bound ([`Self::root_claim_debt_settlement_weight_bound`]). Never below
    /// [`Self::root_claim_hotkey_min_declared_weight`] and never above
    /// [`Self::root_claim_hotkey_declared_weight`].
    ///
    /// A wrapper call (batch, proxy) computes this before it runs any inner call. The
    /// value stays a bound for a claim later in the same transaction: the fund's rows and
    /// queued credits cannot grow in a transaction, except through a `swap_basket` buy or
    /// a hotkey swap, and a claim after one of those is refused
    /// ([`Self::basket_rows_opened_in_current_transaction`]).
    pub fn root_claim_hotkey_declared_weight_for(hotkey: &T::AccountId) -> Weight {
        match Self::root_claim_hotkey_work(hotkey) {
            Some(work) => Self::root_claim_hotkey_weight_for_work(work.units(), work.queued)
                .saturating_add(Self::root_claim_hotkey_sizing_weight(
                    work.rows,
                    work.queued,
                ))
                .saturating_add(Self::root_claim_debt_settlement_weight_bound())
                .max(Self::root_claim_hotkey_min_declared_weight()),
            None => Self::root_claim_hotkey_declared_weight(),
        }
    }

    /// The user transaction that runs now, as `(block, extrinsic index)`. `None` in block
    /// hooks and inherents. There the guard that uses this is off: no user can run a
    /// wrapper call (a batch that declares the weight of its inner calls ahead) in a hook.
    /// Only a call that Root scheduled runs there, and the MEV shield hook has no
    /// decryptor in this runtime. A hook that starts to run user calls must extend the
    /// guard first.
    pub(crate) fn current_transaction() -> Option<(u64, u32)> {
        if !frame_system::Pallet::<T>::inherents_applied() {
            return None;
        }
        frame_system::Pallet::<T>::extrinsic_index()
            .map(|index| (Self::get_current_block_as_u64(), index))
    }

    /// Records that `hotkey`'s fund got a row in the current transaction that its
    /// single-hotkey claim weight had not counted. Returns whether a record was written
    /// (one read and one write); nothing is written outside a user transaction.
    pub(crate) fn note_basket_rows_opened(hotkey: &T::AccountId) -> bool {
        match Self::current_transaction() {
            Some(transaction) => {
                BasketRowsOpenedAt::<T>::insert(hotkey, transaction);
                true
            }
            None => false,
        }
    }

    /// Weight of one [`Self::note_basket_rows_opened`] record.
    pub fn basket_rows_opened_weight() -> Weight {
        T::DbWeight::get().reads_writes(1, 1)
    }

    /// True when a `swap_basket` buy or a hotkey swap gave `hotkey`'s fund a new row
    /// earlier in the current transaction. The weight that
    /// [`Pallet::claim_root_with_hotkey`] declared for this transaction was sized before
    /// that row existed, so the claim must not run.
    pub(crate) fn basket_rows_opened_in_current_transaction(hotkey: &T::AccountId) -> bool {
        Self::current_transaction()
            .is_some_and(|transaction| BasketRowsOpenedAt::<T>::get(hotkey) == Some(transaction))
    }

    /// Hotkeys relevant to a coldkey-wide root claim. Ordinary subnet-only staking hotkeys
    /// are deliberately excluded. A negative basket watermark keeps an unstaked claimant
    /// eligible because it encodes shares which still need to be redeemed.
    pub(crate) fn root_claim_hotkeys(
        coldkey: &T::AccountId,
        staking_hotkeys: Vec<T::AccountId>,
    ) -> Vec<T::AccountId> {
        let credit_limit = crate::MAX_ROOT_CLAIM_WORK
            .saturating_sub(staking_hotkeys.len() as u32)
            .saturating_add(1) as usize;
        let mut hotkeys: BTreeSet<_> = staking_hotkeys
            .into_iter()
            .filter(|hotkey| {
                !Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, NetUid::ROOT)
                    .is_zero()
                    || BasketClaimed::<T>::get(hotkey, coldkey) < 0
                    || DeferredBasketDebts::<T>::contains_key(hotkey, coldkey)
                    || DeferredBasketCashClaimed::<T>::get(hotkey, coldkey) < 0
            })
            .collect();
        hotkeys.extend(HotkeySwapBasketCredits::<T>::iter_key_prefix(coldkey).take(credit_limit));
        hotkeys.into_iter().collect()
    }

    /// True when hotkeys and basket storage rows fit the holdings envelope and
    /// queued credits fit their separate flush allowance. Count raw AlphaV2 rows so
    /// malformed zero rows are charged conservatively, and stop as soon as the bound
    /// is exceeded.
    pub(crate) fn root_claim_fits_budget(hotkeys: &[T::AccountId], budget: u32) -> bool {
        let mut work = u32::try_from(hotkeys.len()).unwrap_or(u32::MAX);
        if work > budget {
            return false;
        }

        let escrow = Self::get_beta_escrow_account_id();
        for hotkey in hotkeys {
            if T::LegacyAlphaCompatibility::get() {
                for _ in Alpha::<T>::iter_prefix((hotkey, &escrow)) {
                    work = work.saturating_add(1);
                    if work > budget {
                        return false;
                    }
                }
            }
            for _ in AlphaV2::<T>::iter_prefix((hotkey, &escrow)) {
                work = work.saturating_add(1);
                if work > budget {
                    return false;
                }
            }
        }
        Self::basket_flush_fits_declared_budget(hotkeys)
    }

    pub(crate) fn root_claim_fits_declared_budget(hotkeys: &[T::AccountId]) -> bool {
        Self::root_claim_fits_budget(hotkeys, Self::root_claim_declared_work())
    }

    /// True when one claim can walk `hotkey`'s fund: the validator, its stored rows, and
    /// the rows its queued credits can open are at most
    /// [`crate::MAX_ROOT_CLAIM_HOTKEY_WORK`] claim units. The call uses
    /// [`Self::root_claim_hotkey_work`] directly; this form stays for the tests.
    #[cfg(test)]
    pub(crate) fn root_claim_hotkey_fits_declared_budget(hotkey: &T::AccountId) -> bool {
        Self::root_claim_hotkey_work(hotkey).is_some()
    }

    /// Actual post-dispatch weight of a root claim: full benchmark units for relationships
    /// classified and slots that did real work (redeemed or swept — a swap plus stake writes
    /// each, floored at the selected hotkey count) plus the cheap per-row scan cost for holdings
    /// that were only valued. This is what lets a fund's claim fee decay as dust rows are
    /// consolidated, and makes a below-threshold no-op cost a scan instead of a full claim.
    /// Work above the fixed admission budget
    /// is refused at dispatch (`RootClaimTooHeavy`) rather than admitted cheaply.
    pub(crate) fn root_claim_actual_weight(
        hotkey_count: u32,
        selection_scanned: u32,
        outcome: &RootClaimOutcome,
    ) -> Weight {
        let active = hotkey_count
            .max(outcome.realized.saturating_add(outcome.swept))
            // Classifying a StakingHotkeys relationship reads the position's share-pool state
            // and basket watermark. Price it conservatively as a full hotkey unit.
            .max(selection_scanned)
            .max(1);
        let scanned = outcome.rows.saturating_sub(outcome.realized);
        <T as crate::pallet::Config>::WeightInfo::claim_root(
            active.saturating_add(u32::try_from(outcome.flush.rows).unwrap_or(u32::MAX)),
        )
        .saturating_add(<T as crate::pallet::Config>::WeightInfo::claim_root_scan(
            scanned,
        ))
        .saturating_add(Self::basket_flush_weight(BasketFlushWork::new(
            outcome.flush.quotes,
            0,
        )))
    }

    /// Weight of a claim's admission scan, charged on top of the work done when an admitted
    /// claim fails: one read per hotkey-or-row unit the row count may walk, the
    /// staking-hotkeys read, and the pending-deposit queue scan at its bound
    /// ([`super::basket_flush::MAX_BASKET_FLUSH_ROWS`] rows). Bounds, not measurements, so
    /// the refund can only under-state the work in the claimant's disfavour.
    pub fn root_claim_admission_weight(units: u32) -> Weight {
        T::DbWeight::get().reads(
            u64::from(units)
                .saturating_add(1)
                .saturating_add(super::basket_flush::MAX_BASKET_FLUSH_ROWS),
        )
    }

    /// Extra fixed DB work of [`Pallet::redeem_basket`] over a single-hotkey root claim:
    /// debiting root reserves and transferring realized TAO to the caller's free balance.
    /// Aliased to `root_claim_hotkey_declared_weight_for` plus these DB terms until CI measures
    /// the dedicated `redeem_basket` benchmark.
    pub fn redeem_basket_payout_weight() -> Weight {
        T::DbWeight::get().reads_writes(5, 5)
    }

    /// Worst-case DB work of [`Pallet::maybe_remove_staking_hotkey`] on a full basket exit:
    /// probing alpha/deferred markers, scanning `AutoStakeDestination` (bounded by
    /// `SubnetLimit`, which netuid allocation reuses from 1), checking lending positions, and
    /// mutating `StakingHotkeys`.
    pub fn redeem_basket_cleanup_weight() -> Weight {
        let auto_stake_reads =
            u64::from(SubnetLimit::<T>::get()).max(MAX_REDEEM_CLEANUP_AUTO_STAKE_SCAN);
        T::DbWeight::get()
            .reads_writes(auto_stake_reads.saturating_add(7), 1)
            .saturating_add(T::Lending::uses_staking_hotkey_weight())
    }

    /// Declared weight of [`Pallet::redeem_basket`] for `hotkey` and `shares`: `Some(0)` rejects
    /// immediately before touching fund storage, while positive/`None` redemptions compose the
    /// measured single-hotkey claim envelope with wallet payout and full-exit cleanup bounds
    /// until CI measures the dedicated `redeem_basket` benchmark.
    pub fn redeem_basket_declared_weight_for(hotkey: &T::AccountId, shares: Option<u64>) -> Weight {
        if shares == Some(0) {
            return T::DbWeight::get().reads(1);
        }
        Self::root_claim_hotkey_declared_weight_for(hotkey)
            .saturating_add(Self::redeem_basket_payout_weight())
            .saturating_add(Self::redeem_basket_cleanup_weight())
    }

    /// Redeems `shares` (or all owed shares when `None`) of `hotkey`'s beta basket directly to
    /// `coldkey`'s free balance, refunding unused declared weight on both success and failure.
    pub fn do_redeem_basket(
        coldkey: T::AccountId,
        hotkey: T::AccountId,
        shares: Option<u64>,
        min_tao_out: TaoBalance,
    ) -> DispatchResultWithPostInfo {
        if shares == Some(0) {
            return Err(Self::fail_with_weight(
                Error::<T>::AmountTooLow,
                T::DbWeight::get().reads(1),
            ));
        }
        ensure!(
            !Self::basket_rows_opened_in_current_transaction(&hotkey),
            Error::<T>::RootClaimTooHeavy
        );
        let Some(work) = Self::root_claim_hotkey_work(&hotkey) else {
            return Err(Error::<T>::RootClaimTooHeavy.into());
        };

        let sizing = Self::root_claim_hotkey_sizing_weight(work.rows, work.queued);
        let settlement =
            Self::root_claim_debt_settlement_weight(Self::root_claim_debts(&hotkey, &coldkey));
        let mut outcome = RootClaimOutcome::default();
        let mut extra_weight = sizing;
        let result = Self::ensure_beta_basket_seed_idle()
            .map_err(DispatchError::from)
            .and_then(|()| {
                with_storage_layer(|| {
                    extra_weight = extra_weight
                        .saturating_add(settlement)
                        .saturating_add(Self::redeem_basket_payout_weight());
                    let (_preview, cleaned) = Self::try_do_redeem_basket(
                        &coldkey,
                        &hotkey,
                        shares,
                        min_tao_out,
                        &mut outcome,
                    )?;
                    if cleaned {
                        extra_weight =
                            extra_weight.saturating_add(Self::redeem_basket_cleanup_weight());
                    }
                    Ok(())
                })
            });
        let weight = Self::root_claim_actual_weight(1, 0, &outcome).saturating_add(extra_weight);
        match result {
            Ok(()) => Ok((Some(weight), Pays::Yes).into()),
            Err(err) => Err(Self::fail_with_weight(err, weight)),
        }
    }

    pub(crate) fn try_do_redeem_basket(
        coldkey: &T::AccountId,
        hotkey: &T::AccountId,
        shares: Option<u64>,
        min_tao_out: TaoBalance,
        outcome: &mut RootClaimOutcome,
    ) -> Result<(BasketRedeemPreview<T::AccountId>, bool), DispatchError> {
        let (flush_work, _, flush_completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
        outcome.flush = flush_work;
        Self::settle_deferred_debts(hotkey, coldkey)?;
        ensure!(flush_completed, Error::<T>::BasketDepositPending);

        let shares_total: u64 = BasketShares::<T>::get(hotkey);
        let owed_shares: u64 = Self::get_basket_owed_shares(hotkey, coldkey).min(shares_total);
        ensure!(shares != Some(0), Error::<T>::AmountTooLow);
        let shares_to_burn = shares.unwrap_or(owed_shares);
        ensure!(
            shares_to_burn > 0 && shares_to_burn <= owed_shares,
            Error::<T>::NotEnoughStakeToWithdraw
        );

        outcome.swept = Self::consolidate_dust_basket_holdings(hotkey);
        let holdings = Self::get_basket_holdings(hotkey);
        outcome.rows = outcome
            .rows
            .saturating_add(u32::try_from(holdings.len()).unwrap_or(u32::MAX));
        let valued_holdings = Self::plan_basket_claim_rows(holdings, shares_to_burn, shares_total)?;

        let (gross_tao, forfeited_tao_est, dust_rows) = Self::execute_basket_redemption(
            hotkey,
            coldkey,
            BasketShareSlice {
                to_burn: shares_to_burn,
                owed: owed_shares,
                total: shares_total,
            },
            &valued_holdings,
            BasketPayout::FreeBalance(min_tao_out),
            outcome,
        )?;
        let cleaned = BasketClaimed::<T>::get(hotkey, coldkey) == 0;
        if cleaned {
            Self::maybe_remove_staking_hotkey(hotkey, coldkey);
        }

        Ok((
            BasketRedeemPreview {
                hotkey: hotkey.clone(),
                owed_shares,
                shares: shares_to_burn,
                gross_tao: gross_tao.into(),
                redeemable_tao: outcome.tao.into(),
                forfeited_tao_est: forfeited_tao_est.into(),
                rows: outcome.rows,
                rows_to_sell: outcome.realized,
                dust_rows,
                swept: outcome.swept,
            },
            cleaned,
        ))
    }

    pub fn do_root_claim(
        coldkey: T::AccountId,
        hotkeys: Vec<T::AccountId>,
    ) -> Result<RootClaimOutcome, DispatchError> {
        Self::do_root_claim_tracked(coldkey, hotkeys).map_err(|(_, err)| err)
    }

    /// [`Self::do_root_claim`] that, on failure, also returns the work done before the
    /// failing hotkey aborted the (rolled-back) claim, so the dispatcher can charge that
    /// work instead of the declared envelope.
    pub fn do_root_claim_tracked(
        coldkey: T::AccountId,
        hotkeys: Vec<T::AccountId>,
    ) -> Result<RootClaimOutcome, (RootClaimOutcome, DispatchError)> {
        Self::ensure_beta_basket_seed_idle()
            .map_err(|err| (RootClaimOutcome::default(), err.into()))?;
        let mut total = RootClaimOutcome::default();
        let result: DispatchResult =
            with_transaction(
                || match Self::try_do_root_claim(coldkey, &hotkeys, &mut total) {
                    Ok(()) => TransactionOutcome::Commit(Ok(())),
                    Err(err) => TransactionOutcome::Rollback(Err(err)),
                },
            );
        match result {
            Ok(()) => Ok(total),
            Err(err) => Err((total, err)),
        }
    }

    fn try_do_root_claim(
        coldkey: T::AccountId,
        hotkeys: &[T::AccountId],
        total: &mut RootClaimOutcome,
    ) -> DispatchResult {
        for hotkey in hotkeys {
            let mut outcome = RootClaimOutcome::default();
            let result = Self::root_claim_for_hotkey_into(hotkey, &coldkey, false, &mut outcome);
            total.accumulate(outcome);
            result?;
        }

        Self::deposit_event(Event::RootClaimed {
            coldkey,
            tao: total.tao.into(),
        });

        Ok(())
    }

    pub fn maybe_add_coldkey_index(coldkey: &T::AccountId) {
        if !StakingColdkeys::<T>::contains_key(coldkey) {
            let n = NumStakingColdkeys::<T>::get();
            StakingColdkeysByIndex::<T>::insert(n, coldkey.clone());
            StakingColdkeys::<T>::insert(coldkey.clone(), n);
            NumStakingColdkeys::<T>::mutate(|n| *n = n.saturating_add(1));
        }
    }

    /// Returns true if `coldkey` still holds any root (netuid 0) stake on any of its
    /// staking hotkeys. Used to decide whether the coldkey should remain indexed in the
    /// staking-coldkey index.
    pub fn coldkey_has_root_stake(coldkey: &T::AccountId) -> bool {
        StakingHotkeys::<T>::get(coldkey).iter().any(|hotkey| {
            !Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, coldkey, NetUid::ROOT)
                .is_zero()
        })
    }

    /// Remove `coldkey` from the staking-coldkey index, compacting by moving the last
    /// entry into the freed slot so the index stays dense in `[0, n)`. This is the inverse
    /// of `maybe_add_coldkey_index` and keeps the
    /// `StakingColdkeys[c] == i <=> StakingColdkeysByIndex[i] == c` bijection consistent.
    pub fn maybe_remove_coldkey_index(coldkey: &T::AccountId) {
        if let Some(idx) = StakingColdkeys::<T>::take(coldkey) {
            let last = NumStakingColdkeys::<T>::get().saturating_sub(1);
            if idx != last
                && let Some(moved) = StakingColdkeysByIndex::<T>::take(last)
            {
                StakingColdkeysByIndex::<T>::insert(idx, moved.clone());
                StakingColdkeys::<T>::insert(moved, idx);
            } else {
                StakingColdkeysByIndex::<T>::remove(idx);
            }
            NumStakingColdkeys::<T>::put(last);
        }
    }

    /// Rebase a staker's claimed watermark by `rate * stake_delta` after their root stake
    /// changed, so a stake change never retroactively grants or destroys accrued claimable.
    /// The watermark is signed and may legitimately go negative (e.g. claim, then unstake).
    fn rebase_basket_claimed_for_stake_delta(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        stake_delta: i128,
    ) -> DispatchResult {
        Self::rebase_deferred_dividends(hotkey, coldkey, stake_delta)?;
        Self::rebase_basket_claimed_watermark(hotkey, coldkey, stake_delta);
        Ok(())
    }

    /// The share part of a stake change of `stake_delta`: move the claimed watermark by
    /// `rate * stake_delta`. The caller rebases the deferred dividends first.
    pub(super) fn rebase_basket_claimed_watermark(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        stake_delta: i128,
    ) {
        let rate = BasketRate::<T>::get(hotkey);
        if rate == I96F32::saturating_from_num(0) {
            return;
        }
        BasketClaimed::<T>::mutate(hotkey, coldkey, |claimed| {
            *claimed = claimed.saturating_add(
                rate.saturating_mul(I96F32::saturating_from_num(stake_delta))
                    .saturating_to_num::<i128>(),
            );
        });
    }

    /// Grant `shares` fund shares to a staker unconditionally by decrementing their signed
    /// claimed watermark: `owed = rate * root_stake - claimed`, so a negative watermark is a
    /// share grant that needs no root stake and survives stake-change rebasing (which is
    /// additive). The caller must mint the same `shares` into [`BasketShares`], preserving
    /// `Σ owed == BasketShares`.
    fn grant_basket_shares(hotkey: &T::AccountId, coldkey: &T::AccountId, shares: u64) {
        BasketClaimed::<T>::mutate(hotkey, coldkey, |claimed| {
            *claimed = claimed.saturating_sub(i128::from(shares));
        });
    }

    /// Watermark rebase for a root-stake increase of `amount`.
    pub fn add_stake_adjust_root_claimed_for_hotkey_and_coldkey(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        amount: u64,
    ) -> DispatchResult {
        Self::rebase_basket_claimed_for_stake_delta(hotkey, coldkey, i128::from(amount))
    }

    /// Watermark rebase for a root-stake decrease of `amount`.
    pub fn remove_stake_adjust_root_claimed_for_hotkey_and_coldkey(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        amount: AlphaBalance,
    ) -> DispatchResult {
        Self::rebase_basket_claimed_for_stake_delta(
            hotkey,
            coldkey,
            i128::from(u64::from(amount)).saturating_neg(),
        )
    }

    /// Moves a staker's claimed watermark on `hotkey` to a new coldkey (used by coldkey swaps;
    /// hotkey swaps migrate all watermarks via `transfer_basket_for_new_hotkey`).
    ///
    /// Returns `ArithmeticError::Overflow` when the summed watermark does not fit in
    /// `i128`. Callers run inside a transactional coldkey swap so the take is rolled
    /// back with the rest of the swap.
    pub fn transfer_basket_claimed_for_new_coldkey(
        hotkey: &T::AccountId,
        old_coldkey: &T::AccountId,
        new_coldkey: &T::AccountId,
    ) -> DispatchResult {
        Self::settle_deferred_debts(hotkey, old_coldkey)?;
        Self::settle_deferred_debts(hotkey, new_coldkey)?;
        let old_cash = DeferredBasketCashClaimed::<T>::take(hotkey, old_coldkey);
        if old_cash != 0 {
            DeferredBasketCashClaimed::<T>::try_mutate(
                hotkey,
                new_coldkey,
                |claimed| -> DispatchResult {
                    *claimed = claimed
                        .checked_add(old_cash)
                        .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                    Ok(())
                },
            )?;
        }
        let old_debts = DeferredBasketDebts::<T>::take(hotkey, old_coldkey);
        if !old_debts.is_empty() {
            DeferredBasketDebts::<T>::try_mutate(hotkey, new_coldkey, |debts| -> DispatchResult {
                for (netuid, debt) in old_debts {
                    if let Some(existing) = debts.get_mut(&netuid) {
                        ensure!(
                            existing.generation == debt.generation,
                            DispatchError::Other("unsettled dividend generation")
                        );
                        existing.amount = existing
                            .amount
                            .checked_add(debt.amount)
                            .ok_or(sp_runtime::ArithmeticError::Overflow)?;
                        DeferredBasketRates::<T>::mutate(hotkey, netuid, |state| {
                            if let Some(state) = state {
                                state.debt_count = state.debt_count.saturating_sub(1);
                            }
                        });
                    } else {
                        debts
                            .try_insert(netuid, debt)
                            .map_err(|_| Error::<T>::BasketDepositPending)?;
                    }
                }
                Ok(())
            })?;
        }
        // Sum the two already-claimed watermarks. When BOTH the source and the destination
        // hold a legitimate watermark — e.g. a coldkey swap onto a hotkey the new coldkey has
        // already staked to — the merged "already claimed" total is old + new. Taking the max
        // would drop one side, under-count what has already been claimed, and cause a future
        // over-payment / double-claim (see GHSA-2026-010 for the hotkey-swap analog, which is
        // prevented upstream by the root-swap cleanliness gate in `do_swap_hotkey`).
        //
        // Fail closed on i128 overflow rather than saturating: a saturated watermark
        // under-counts already-claimed value and re-opens a double-claim window.
        let old_claimed: i128 = BasketClaimed::<T>::take(hotkey, old_coldkey);
        if old_claimed != 0 {
            let dest_claimed: i128 = BasketClaimed::<T>::get(hotkey, new_coldkey);
            let sum = dest_claimed
                .checked_add(old_claimed)
                .ok_or(sp_runtime::ArithmeticError::Overflow)?;
            BasketClaimed::<T>::insert(hotkey, new_coldkey, sum);
        }
        if HotkeySwapBasketCredits::<T>::take(old_coldkey, hotkey).is_some() {
            HotkeySwapBasketCredits::<T>::insert(new_coldkey, hotkey, ());
        }
        Ok(())
    }

    /// Migrates a validator's entire fund to a new hotkey: shares, rate, per-coldkey watermarks,
    /// and every escrow holding, moved by value. The caller must guarantee the new hotkey is
    /// clean on root (enforced by `do_swap_hotkey`), so this is a move, not a merge.
    ///
    /// Returns the number of `BasketClaimed` plus queued `PendingBasketDeposits` rows moved
    /// so the caller can charge weight. Claimant rows are unbounded (same class of work as
    /// moving stake coldkeys): a popular root validator must still be able to hotkey-swap;
    /// the extrinsic pays the resulting weight rather than hard-failing above
    /// [`crate::MAX_ROOT_CLAIM_WORK`].
    pub fn transfer_basket_for_new_hotkey(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
    ) -> u32 {
        let auto_stake_coldkeys = Self::auto_stake_coldkeys_for_hotkey(old_hotkey);
        Self::transfer_basket_for_new_hotkey_with_auto_stake(old_hotkey, new_hotkey, |coldkey| {
            auto_stake_coldkeys.contains(coldkey)
        })
        .0
    }

    pub(crate) fn transfer_basket_for_new_hotkey_with_auto_stake(
        old_hotkey: &T::AccountId,
        new_hotkey: &T::AccountId,
        has_auto_stake: impl Fn(&T::AccountId) -> bool,
    ) -> (u32, BTreeSet<T::AccountId>) {
        let shares = BasketShares::<T>::take(old_hotkey);
        if shares != 0 {
            BasketShares::<T>::mutate(new_hotkey, |p| *p = p.saturating_add(shares));
        }

        let rate = BasketRate::<T>::take(old_hotkey);
        if rate != I96F32::saturating_from_num(0) {
            BasketRate::<T>::mutate(new_hotkey, |r| *r = r.saturating_add(rate));
        }

        // Display state (frozen baseline + TWR) follows the fund; the clean-root gate
        // guarantees the destination holds none, so this is a pure move.
        Self::transfer_beta_display_state(old_hotkey, new_hotkey);

        // Lifetime performance counters follow the fund.
        let deposited = BasketDepositedTao::<T>::take(old_hotkey);
        if !deposited.is_zero() {
            BasketDepositedTao::<T>::mutate(new_hotkey, |t| *t = t.saturating_add(deposited));
        }
        let redeemed = BasketRedeemedTao::<T>::take(old_hotkey);
        if !redeemed.is_zero() {
            BasketRedeemedTao::<T>::mutate(new_hotkey, |t| *t = t.saturating_add(redeemed));
        }

        // One row per historical coldkey — may be large; weight is charged by the caller.
        let claimed_entries: Vec<(T::AccountId, i128)> =
            BasketClaimed::<T>::iter_prefix(old_hotkey).collect();
        let (deferred_rows, mut migrated_coldkeys) =
            Self::move_deferred_dividends(old_hotkey, new_hotkey);
        let mut moved_rows = u32::try_from(claimed_entries.len())
            .unwrap_or(u32::MAX)
            .saturating_add(deferred_rows);
        for (coldkey, claimed) in claimed_entries {
            BasketClaimed::<T>::remove(old_hotkey, &coldkey);
            BasketClaimed::<T>::mutate(new_hotkey, &coldkey, |c| {
                *c = c.saturating_add(claimed);
            });
            if (HotkeySwapBasketCredits::<T>::take(&coldkey, old_hotkey).is_some() || claimed < 0)
                && !StakingHotkeys::<T>::get(&coldkey).contains(new_hotkey)
            {
                HotkeySwapBasketCredits::<T>::insert(&coldkey, new_hotkey, ());
            }
            migrated_coldkeys.insert(coldkey);
        }
        // Basket-only buyers have no alpha on `old_hotkey` and are not visited by the stake
        // coldkey cleanup loop; drop `old_hotkey` from `StakingHotkeys` once all basket and
        // deferred watermarks have moved off it.
        for coldkey in &migrated_coldkeys {
            Self::maybe_remove_staking_hotkey_with(old_hotkey, coldkey, || has_auto_stake(coldkey));
        }

        // Banked sell allowance and live-alpha watermarks follow the fund so a hotkey
        // swap cannot reset (or inflate) the inflation-matched unlock. Settle BOTH sides
        // against the ORIGINAL holdings first — before any pending/escrow move — so an
        // empty destination with R_last=0 cannot bank live×R on the post-move holding.
        // Subnet live-alpha totals are unchanged (same escrow + pending; watermarks move).
        let old_holdings: sp_std::vec::Vec<_> = Self::get_basket_holdings(old_hotkey);
        let new_holdings: sp_std::vec::Vec<_> = Self::get_basket_holdings(new_hotkey);
        let settle_netuids: BTreeSet<_> = BasketSellRateLast::<T>::iter_prefix(old_hotkey)
            .map(|(netuid, _)| netuid)
            .chain(BasketSellAllowance::<T>::iter_prefix(old_hotkey).map(|(netuid, _)| netuid))
            .chain(BasketLiveAlpha::<T>::iter_prefix(old_hotkey).map(|(netuid, _)| netuid))
            .chain(PendingBasketDeposits::<T>::iter_prefix(old_hotkey).map(|(netuid, _)| netuid))
            .chain(old_holdings.iter().map(|(netuid, _)| *netuid))
            .chain(BasketSellRateLast::<T>::iter_prefix(new_hotkey).map(|(netuid, _)| netuid))
            .chain(BasketSellAllowance::<T>::iter_prefix(new_hotkey).map(|(netuid, _)| netuid))
            .chain(BasketLiveAlpha::<T>::iter_prefix(new_hotkey).map(|(netuid, _)| netuid))
            .chain(PendingBasketDeposits::<T>::iter_prefix(new_hotkey).map(|(netuid, _)| netuid))
            .chain(new_holdings.iter().map(|(netuid, _)| *netuid))
            .collect();
        moved_rows = moved_rows.saturating_add(settle_netuids.len() as u32);
        for netuid in &settle_netuids {
            Self::settle_basket_sell_allowance(old_hotkey, *netuid);
            Self::settle_basket_sell_allowance(new_hotkey, *netuid);
        }

        // Queued dividend credits follow the fund. The clean-root guard doesn't inspect
        // the queue, so the new hotkey may hold threshold-deferred dust credits of its
        // own; per-origin amounts merge additively, which is exactly enqueue semantics.
        let pending: Vec<(NetUid, AlphaBalance)> =
            PendingBasketDeposits::<T>::drain_prefix(old_hotkey).collect();
        moved_rows = moved_rows.saturating_add(pending.len() as u32);
        let mut fund_grew = !pending.is_empty();
        for (netuid, alpha) in pending {
            PendingBasketDeposits::<T>::mutate(new_hotkey, netuid, |p| {
                *p = p.saturating_add(alpha);
            });
        }

        let escrow = Self::get_beta_escrow_account_id();
        for (netuid, alpha) in old_holdings {
            let alpha_moved = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                old_hotkey, &escrow, netuid, alpha,
            );
            Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
                new_hotkey,
                &escrow,
                netuid,
                alpha_moved,
            );
            fund_grew = true;
        }

        // Per-fund live-alpha watermarks follow the fund; subnet totals are unchanged.
        let live_rows: sp_std::vec::Vec<_> =
            BasketLiveAlpha::<T>::iter_prefix(old_hotkey).collect();
        moved_rows = moved_rows.saturating_add(live_rows.len() as u32);
        for (netuid, old_live) in live_rows {
            BasketLiveAlpha::<T>::remove(old_hotkey, netuid);
            if old_live == 0 {
                continue;
            }
            BasketLiveAlpha::<T>::mutate(new_hotkey, netuid, |live| {
                *live = live.saturating_add(old_live);
            });
        }

        // Banked allowance and R_last follow after settle (do not settle again).
        let allowance_rows: sp_std::vec::Vec<_> =
            BasketSellAllowance::<T>::iter_prefix(old_hotkey).collect();
        moved_rows = moved_rows.saturating_add(allowance_rows.len() as u32);
        for (netuid, old_allowance) in allowance_rows {
            BasketSellAllowance::<T>::remove(old_hotkey, netuid);
            if old_allowance.is_zero() {
                continue;
            }
            BasketSellAllowance::<T>::mutate(new_hotkey, netuid, |allowance| {
                *allowance = allowance.saturating_add(old_allowance);
            });
        }
        let rate_last_rows: sp_std::vec::Vec<_> =
            BasketSellRateLast::<T>::iter_prefix(old_hotkey).collect();
        moved_rows = moved_rows.saturating_add(rate_last_rows.len() as u32);
        for (netuid, old_r_last) in rate_last_rows {
            BasketSellRateLast::<T>::remove(old_hotkey, netuid);
            // Keep the later watermark so the merged fund does not double-settle.
            BasketSellRateLast::<T>::mutate(new_hotkey, netuid, |r_last| {
                if old_r_last > *r_last {
                    *r_last = old_r_last;
                }
            });
        }

        // The new hotkey's fund now has rows and queued credits that a single-hotkey claim
        // declared earlier in this transaction did not count. The old hotkey's record is
        // obsolete: its fund is empty. Charged as one more moved row.
        BasketRowsOpenedAt::<T>::remove(old_hotkey);
        if fund_grew && Self::note_basket_rows_opened(new_hotkey) {
            moved_rows = moved_rows.saturating_add(1);
        }
        // The kept count of the old hotkey is obsolete too. Without this, each hotkey that
        // a fund leaves would keep a record. Charged as one more moved row.
        if BasketRowsCountedAt::<T>::take(old_hotkey).is_some() {
            moved_rows = moved_rows.saturating_add(1);
        }

        // Trading guardrails follow the fund so a hotkey swap can neither escape a
        // governance freeze nor refill the turnover bucket. The freeze is copied, not
        // moved: a later swap back onto the old hotkey must still find it frozen. The
        // bucket is carried conservatively: the lower level and the later refill block.
        if BasketTradingFrozen::<T>::contains_key(old_hotkey) {
            BasketTradingFrozen::<T>::insert(new_hotkey, ());
        }
        if let Some((old_level, old_block)) = BasketTradeBucket::<T>::take(old_hotkey) {
            let carried = match BasketTradeBucket::<T>::get(new_hotkey) {
                Some((new_level, new_block)) => {
                    (old_level.min(new_level), old_block.max(new_block))
                }
                None => (old_level, old_block),
            };
            BasketTradeBucket::<T>::insert(new_hotkey, carried);
        }

        // Destination-flow counters follow the fund so a hotkey swap cannot
        // reset wash headroom. Carry the higher used amount and the later block,
        // including zero-holding dests (post-unwind). Identity<NetUid> bounds
        // this prefix to 2^16 rows; each row is charged like claimed/pending so
        // the walk is not free. Do not drop leftovers: skipping a dest would
        // reset that dest's wash headroom.
        let used_rows: sp_std::vec::Vec<_> =
            BasketLiquidityUsed::<T>::iter_prefix(old_hotkey).collect();
        moved_rows = moved_rows.saturating_add(used_rows.len() as u32);
        for (netuid, (old_used, old_block)) in used_rows {
            BasketLiquidityUsed::<T>::remove(old_hotkey, netuid);
            let carried = match BasketLiquidityUsed::<T>::get(new_hotkey, netuid) {
                Some((new_used, new_block)) => (old_used.max(new_used), old_block.max(new_block)),
                None => (old_used, old_block),
            };
            BasketLiquidityUsed::<T>::insert(new_hotkey, netuid, carried);
        }

        (moved_rows, migrated_coldkeys)
    }

    /// Converts validators' basket holdings on a dissolving subnet into each fund's root
    /// (TAO) slot, metered and resumable via `last_key` over [`BasketShares`] keys.
    ///
    /// Escrow alpha is sold once per fund and held as root stake under the same escrow.
    /// Fund shares, rates, and watermarks are untouched — NAV is continuous across the
    /// conversion (minus slippage). A terminally shallow holding is explicitly written off;
    /// any unknown failure is logged and leaves the slot for generic teardown. Returns
    /// `(done, next_cursor)`.
    pub fn convert_subnet_basket_holdings_to_root(
        netuid: NetUid,
        weight_meter: &mut WeightMeter,
        last_key: Option<Vec<u8>>,
    ) -> (bool, Option<Vec<u8>>) {
        // Budget covers stake reads, AMM swap bookkeeping, TAO transfer, root-slot credit,
        // and the conversion event for one non-empty holding.
        let per_key = T::DbWeight::get().reads_writes(32, 20);
        let escrow = Self::get_beta_escrow_account_id();

        let mut keys = match &last_key {
            Some(raw_key) => BasketShares::<T>::iter_keys_from(raw_key.clone()),
            None => BasketShares::<T>::iter_keys(),
        };

        // Preserve the inbound cursor if this call cannot afford even one key, so a tight
        // weight budget does not rewind the scan and re-convert already-handled funds.
        let mut cursor = last_key;
        for hotkey in keys.by_ref() {
            if !weight_meter.can_consume(per_key) {
                return (false, cursor);
            }
            weight_meter.consume(per_key);
            if DeferredBasketRates::<T>::contains_key(&hotkey, netuid) {
                if !weight_meter.can_consume(per_key) {
                    return (false, cursor);
                }
                weight_meter.consume(per_key);
                let alpha = PendingBasketDeposits::<T>::get(&hotkey, netuid);
                if Self::dissolve_deferred_dividend(&hotkey, netuid, alpha).is_err() {
                    return (false, cursor);
                }
            }
            // Conversion creates escrow root stake, which must not capture a fraction of
            // dividends earned before it existed. Settle first if this call's meter can afford
            // the bounded work; otherwise preserve the cursor for the next cleanup call.
            let held = Self::get_stake_for_hotkey_and_coldkey_on_subnet(&hotkey, &escrow, netuid);
            if !held.is_zero()
                && PendingBasketDeposits::<T>::iter_key_prefix(&hotkey)
                    .next()
                    .is_some()
            {
                let check_weight = Self::root_pending_dividend_weight_for(&hotkey, true);
                if !weight_meter.can_consume(check_weight) {
                    return (false, cursor);
                }
                weight_meter.consume(check_weight);
                let (_, _, completed) = Self::flush_basket_deposits_for_hotkey(&hotkey);
                if !completed {
                    return (false, cursor);
                }
            }
            // Dissolution is exempt from the inflation-matched sell cap so teardown cannot stall.
            // Always clear orphaned per-fund sell-cap rows for this netuid, even when the
            // escrow holding is already zero (allowance / R_last / live watermark leftovers).
            Self::convert_basket_holding_to_root(&hotkey, &escrow, netuid);
            Self::clear_basket_sell_cap_for_fund(&hotkey, netuid);
            cursor = Some(BasketShares::<T>::hashed_key_for(hotkey));
        }

        (true, None)
    }

    /// Returns `true` when the holding was converted (false: nothing held, or the
    /// conversion rolled back on a failed swap).
    ///
    /// Dissolution and dust consolidation call this path: teardown must not stall, and
    /// dust proceeds stay in the fund's root cash (hygiene, not a claimant extraction).
    /// Neither path debits [`BasketSellAllowance`] during the sale; callers clear sell-cap
    /// rows after conversion so a reused netuid cannot inherit stale unlock state.
    pub(crate) fn convert_basket_holding_to_root(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        netuid: NetUid,
    ) -> bool {
        let holding_alpha =
            Self::get_stake_for_hotkey_and_coldkey_on_subnet(hotkey, escrow, netuid);
        if holding_alpha.is_zero() {
            // Still drop orphaned sell-cap rows for this fund+netuid.
            Self::clear_basket_sell_cap_for_fund(hotkey, netuid);
            return false;
        }

        with_transaction(|| {
            // Settle + shrink live total before the escrow debit (dust / dissolution).
            Self::note_basket_holding_decrease(hotkey, netuid, holding_alpha.to_u64());
            Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
                hotkey,
                escrow,
                netuid,
                holding_alpha,
            );

            let (tao, unsold) = match Self::sell_basket_alpha_for_root_tao(netuid, holding_alpha) {
                Ok(res) => res,
                Err(err) => {
                    log::error!("Error converting basket holding to root: {err:?}");
                    return TransactionOutcome::Rollback(Err(err));
                }
            };

            let wrote_off = Self::settle_unsold_basket_alpha(hotkey, escrow, netuid, unsold);
            if !unsold.is_zero() && !wrote_off {
                return TransactionOutcome::Rollback(Err(Error::<T>::AmountTooLow.into()));
            }
            Self::clear_basket_sell_cap_for_fund(hotkey, netuid);

            if !tao.is_zero() {
                // Hold the realized TAO as the fund's root-slot (cash) position.
                Self::credit_root_slot(hotkey, escrow, tao);

                Self::deposit_event(Event::BasketHoldingConverted {
                    hotkey: hotkey.clone(),
                    netuid,
                    tao,
                });
            }

            TransactionOutcome::Commit(Ok::<(), DispatchError>(()))
        })
        .is_ok()
    }

    pub(super) fn is_unsellable_basket_swap_error(err: &DispatchError) -> bool {
        matches!(
            T::SwapInterface::classify_failure(err),
            SwapFailureKind::TerminalLiquidity
                | SwapFailureKind::ZeroOutput
                | SwapFailureKind::PriceLimit
        )
    }

    pub(super) fn write_off_basket_alpha(
        hotkey: &T::AccountId,
        netuid: NetUid,
        alpha: AlphaBalance,
    ) {
        if alpha.is_zero() {
            return;
        }
        Self::flow_burn(netuid, alpha);
        Self::burn_subnet_alpha(netuid, alpha);
        Self::deposit_event(Event::BasketAlphaWrittenOff {
            hotkey: hotkey.clone(),
            netuid,
            alpha,
        });
    }

    /// Settles leftover `unsold` alpha from [`Self::sell_basket_alpha_for_root_tao`]: writes it
    /// off on a dissolved subnet (returning `true`), or re-credits escrow on a live subnet.
    pub(super) fn settle_unsold_basket_alpha(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        netuid: NetUid,
        unsold: AlphaBalance,
    ) -> bool {
        if unsold.is_zero() {
            return false;
        }
        if !NetworksAdded::<T>::get(netuid) {
            Self::write_off_basket_alpha(hotkey, netuid, unsold);
            return true;
        }
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(hotkey, escrow, netuid, unsold);
        Self::note_basket_holding_increase(hotkey, netuid, unsold.to_u64());
        false
    }

    /// Sells basket `alpha` on `netuid` for TAO and lands it in the root subnet account, booking
    /// the protocol outflow. Returns `(realized_tao, unsold_alpha)`; on a dissolved subnet an
    /// unsellable error returns `Ok((0, alpha))` so callers settle it via
    /// [`Self::settle_unsold_basket_alpha`].
    pub(super) fn sell_basket_alpha_for_root_tao(
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<(TaoBalance, AlphaBalance), DispatchError> {
        let dissolved = !NetworksAdded::<T>::get(netuid);
        let total_stake_before_sale = dissolved.then(TotalStake::<T>::get);
        let (tao, unsold) = match Self::swap_basket_alpha_for_tao_chunks(netuid, alpha) {
            Ok(res) => res,
            Err(err) if dissolved && Self::is_unsellable_basket_swap_error(&err) => {
                return Ok((TaoBalance::ZERO, alpha));
            }
            Err(err) => {
                log::warn!("Unable to swap basket alpha for TAO: {err:?}");
                return Err(err);
            }
        };

        // On a dissolved subnet the whole `SubnetTAO` already left `TotalStake` when the
        // network was removed (`do_dissolve_network`), so the sale's own `TotalStake`
        // decrement (`swap_alpha_for_tao`) took it out a second time. Restore the exact
        // pre-sale value rather than the nominal proceeds: the decrement saturates, so
        // adding all proceeds could restore more than it removed. Callers that move TAO into
        // root reserves (`credit_root_slot` / `credit_root_reserves`) book it once; callers
        // paying free balance leave `TotalStake` unchanged. Finney drifted by exactly the
        // converted amount when subnet 108 dissolved (block 9111229).
        if let Some(total_stake_before_sale) = total_stake_before_sale {
            TotalStake::<T>::put(total_stake_before_sale);
        }

        if !tao.is_zero() {
            let root_subnet_account_id = Self::get_subnet_account_id(NetUid::ROOT)
                .ok_or(Error::<T>::RootNetworkDoesNotExist)?;

            Self::transfer_tao_from_subnet(netuid, &root_subnet_account_id, tao.into())
                .inspect_err(|err| {
                    log::error!("Error transferring basket TAO from subnet: {err:?}")
                })?;

            Self::flow_sell(netuid, tao);
            Self::record_protocol_outflow(netuid, tao);
        }

        Ok((tao, unsold))
    }

    /// Execute a fee-free protocol alpha sale in reserve-bounded chunks. Returns
    /// `(realized_tao, unsold_alpha)` without burning; callers settle any `unsold_alpha`.
    pub(crate) fn swap_basket_alpha_for_tao_chunks(
        netuid: NetUid,
        alpha: AlphaBalance,
    ) -> Result<(TaoBalance, AlphaBalance), DispatchError> {
        with_transaction(|| {
            let result = (|| {
                if alpha.is_zero() {
                    return Ok((TaoBalance::ZERO, AlphaBalance::ZERO));
                }
                if SubnetMechanism::<T>::get(netuid) != 1 {
                    return Self::swap_alpha_for_tao(
                        netuid,
                        alpha,
                        T::SwapInterface::min_price::<TaoBalance>(),
                        true,
                    )
                    .map(|out| (out.amount_paid_out, AlphaBalance::ZERO));
                }

                let mut remaining = alpha.to_u64();
                let mut total_tao = 0u64;
                while remaining > 0 {
                    let maximum =
                        T::SwapInterface::max_swap_input::<GetTaoForAlpha<T>>(netuid).to_u64();
                    // Let the engine return its concrete failure when the input reserve is zero.
                    let chunk = if maximum == 0 {
                        remaining
                    } else {
                        remaining.min(maximum)
                    };
                    let out = match Self::swap_alpha_for_tao(
                        netuid,
                        chunk.into(),
                        T::SwapInterface::min_price::<TaoBalance>(),
                        true,
                    ) {
                        Ok(out) => out,
                        Err(err)
                            if total_tao > 0 && Self::is_unsellable_basket_swap_error(&err) =>
                        {
                            break;
                        }
                        Err(err) => return Err(err),
                    };
                    let consumed = out
                        .amount_paid_in
                        .to_u64()
                        .saturating_add(out.fee_paid.to_u64());
                    if consumed == 0 {
                        break;
                    }
                    remaining = remaining.saturating_sub(consumed);
                    total_tao = total_tao.saturating_add(out.amount_paid_out.to_u64());
                }
                Ok((total_tao.into(), remaining.into()))
            })();
            match result {
                Ok(res) => TransactionOutcome::Commit(Ok(res)),
                Err(err) => TransactionOutcome::Rollback(Err(err)),
            }
        })
    }

    /// Buy basket alpha in reserve-bounded chunks for oversized user deposits. Swap fees are
    /// charged: the depositor pays their own entry cost. Returns `(bought_alpha, paid_in_tao)`.
    pub(crate) fn swap_basket_tao_for_alpha_chunks(
        netuid: NetUid,
        tao: TaoBalance,
    ) -> Result<(AlphaBalance, TaoBalance), DispatchError> {
        with_transaction(|| {
            let result = (|| {
                if tao.is_zero() {
                    return Ok((AlphaBalance::ZERO, TaoBalance::ZERO));
                }
                if SubnetMechanism::<T>::get(netuid) != 1 {
                    let out = Self::swap_tao_for_alpha(
                        netuid,
                        tao,
                        T::SwapInterface::max_price(),
                        false,
                    )?;
                    return Ok((out.amount_paid_out, out.amount_paid_in));
                }

                let mut remaining = tao.to_u64();
                let mut total_alpha = 0u64;
                let mut total_paid_in = 0u64;
                let mut total_author_fee = 0u64;
                while remaining > 0 {
                    let maximum =
                        T::SwapInterface::max_swap_input::<GetAlphaForTao<T>>(netuid).to_u64();
                    let chunk = if maximum == 0 {
                        remaining
                    } else {
                        remaining.min(maximum)
                    };
                    let out = Self::swap_tao_for_alpha(
                        netuid,
                        chunk.into(),
                        T::SwapInterface::max_price(),
                        false,
                    )?;
                    let consumed = out
                        .amount_paid_in
                        .to_u64()
                        .saturating_add(out.fee_paid.to_u64());
                    ensure!(consumed > 0, Error::<T>::AmountTooLow);
                    remaining = remaining.saturating_sub(consumed);
                    total_alpha = total_alpha.saturating_add(out.amount_paid_out.to_u64());
                    total_paid_in = total_paid_in.saturating_add(out.amount_paid_in.to_u64());
                    total_author_fee =
                        total_author_fee.saturating_add(out.fee_to_block_author.to_u64());
                }
                if total_author_fee > 0 {
                    Self::settle_tao_fee_to_author(netuid, total_author_fee.into())?;
                }
                Ok((total_alpha.into(), total_paid_in.into()))
            })();
            match result {
                Ok(out) => TransactionOutcome::Commit(Ok(out)),
                Err(err) => TransactionOutcome::Rollback(Err(err)),
            }
        })
    }

    /// Drop a dissolving subnet's entries from the LEGACY per-subnet claimable rates. The
    /// live basket state is fund-level (no per-subnet entitlement), so only the legacy
    /// storage — kept for `migrate_seed_beta_basket` — needs per-subnet cleanup.
    pub fn clean_up_root_claimable_for_subnet(
        netuid: NetUid,
        weight_meter: &mut WeightMeter,
        last_key: Option<Vec<u8>>,
    ) -> (bool, Option<Vec<u8>>) {
        let iter = match last_key {
            Some(raw_key) => RootClaimable::<T>::iter_from(raw_key),
            None => RootClaimable::<T>::iter(),
        };

        fn filter_claimable(
            claimable: &BTreeMap<NetUid, I96F32>,
            netuid: NetUid,
        ) -> BTreeMap<NetUid, I96F32> {
            let mut result = claimable.clone();
            if result.contains_key(&netuid) {
                result.remove(&netuid);
            }
            result
        }

        let (read_all, last_item) = Self::remove_storage_entries_for_netuid(
            weight_meter,
            iter,
            |(_, _)| true,
            |(hotkey, claimable)| (hotkey.clone(), claimable.clone()),
            |(hotkey, claimable)| {
                RootClaimable::<T>::insert(hotkey, filter_claimable(claimable, netuid))
            },
            1,
        );

        (
            read_all,
            last_item.map(|(hotkey, _)| RootClaimable::<T>::hashed_key_for(&hotkey)),
        )
    }

    /// Drop a dissolving subnet's LEGACY claimed watermarks (kept for `migrate_seed_beta_basket`).
    pub fn clean_up_root_claimed_for_subnet(
        netuid: NetUid,
        weight_meter: &mut WeightMeter,
    ) -> bool {
        clear_prefix_with_meter(weight_meter, T::DbWeight::get().writes(1), |limit| {
            RootClaimed::<T>::clear_prefix((netuid,), limit, None)
        })
    }

    /// Credit `amount` TAO onto the root pool's reserves. Root has no AMM pool, so whenever TAO is
    /// placed on root these three storages must be moved in lockstep by hand (subnets get this for
    /// free inside `swap_tao_for_alpha`). Single source of truth for that invariant.
    pub(crate) fn credit_root_reserves(amount: TaoBalance) {
        SubnetTAO::<T>::mutate(NetUid::ROOT, |total| *total = total.saturating_add(amount));
        SubnetAlphaOut::<T>::mutate(NetUid::ROOT, |total| {
            *total = total.saturating_add(u64::from(amount).into())
        });
        TotalStake::<T>::mutate(|total| *total = total.saturating_add(amount));
    }

    /// Exact inverse of [`Self::credit_root_reserves`]: TAO leaving the root slot (e.g. a
    /// basket trade selling out of the fund's cash position) unwinds the same three storages.
    pub(super) fn debit_root_reserves(amount: TaoBalance) {
        SubnetTAO::<T>::mutate(NetUid::ROOT, |total| *total = total.saturating_sub(amount));
        SubnetAlphaOut::<T>::mutate(NetUid::ROOT, |total| {
            *total = total.saturating_sub(u64::from(amount).into())
        });
        TotalStake::<T>::mutate(|total| *total = total.saturating_sub(amount));
    }

    /// Place `tao` into the fund's root cash slot: the escrow's root stake row (TAO at 1:1,
    /// there is no pool to buy from) and the root reserves move together.
    pub(crate) fn credit_root_slot(hotkey: &T::AccountId, escrow: &T::AccountId, tao: TaoBalance) {
        Self::increase_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            escrow,
            NetUid::ROOT,
            tao.to_u64().into(),
        );
        Self::credit_root_reserves(tao);
    }

    /// Exact inverse of [`Self::credit_root_slot`]: take `tao` out of the fund's root cash
    /// slot, moving the escrow's root stake row and the root reserves together. Returns the
    /// TAO that really left the slot; the reserves move by that amount, never by `tao`, so a
    /// short debit of the stake row cannot leave the reserves understated.
    pub(super) fn debit_root_slot(
        hotkey: &T::AccountId,
        escrow: &T::AccountId,
        tao: TaoBalance,
    ) -> TaoBalance {
        let removed: TaoBalance = Self::decrease_stake_for_hotkey_and_coldkey_on_subnet(
            hotkey,
            escrow,
            NetUid::ROOT,
            tao.to_u64().into(),
        )
        .to_u64()
        .into();
        Self::debit_root_reserves(removed);
        removed
    }
}
