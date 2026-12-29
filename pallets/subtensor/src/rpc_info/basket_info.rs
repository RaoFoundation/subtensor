extern crate alloc;

use frame_support::pallet_prelude::{Decode, Encode};
use frame_support::storage::{TransactionOutcome, with_transaction};
use sp_runtime::DispatchError;
use substrate_fixed::types::U64F64;
use subtensor_runtime_common::{AlphaBalance, NetUid, TaoBalance};
use subtensor_swap_interface::SwapHandler;

use super::*;

/// One holding inside a validator's beta basket, valued two ways: `spot_tao` marks at the
/// pool's spot price (`price * alpha`, comparable across explorers), `realizable_tao` is the
/// slippage-aware quote a full redemption would fetch right now (what NAV is built from).
#[freeze_struct("eb63d95e3b7a7bc7")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketHolding {
    pub netuid: NetUid,
    pub alpha: AlphaBalance,
    pub spot_tao: TaoBalance,
    pub realizable_tao: TaoBalance,
}

/// Everything an explorer needs to render one validator's beta basket in a single call:
/// valuation (realizable NAV and spot NAV), share supply (share price = `nav_tao / shares`),
/// lifetime flow counters (performance = `(nav + redeemed) / deposited`), and the per-subnet
/// holdings breakdown.
#[freeze_struct("f58c97af0cb26e41")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketSummary<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// Realizable (slippage-aware) NAV in TAO — the fund's redemption value.
    pub nav_tao: TaoBalance,
    /// Spot-marked NAV in TAO (`Σ price * alpha`) — the fund's headline mark.
    pub spot_nav_tao: TaoBalance,
    /// Outstanding fund shares `P`.
    pub shares: u64,
    /// Lifetime TAO value deposited into the fund.
    pub deposited_tao: TaoBalance,
    /// Lifetime TAO redeemed (claimed) out of the fund.
    pub redeemed_tao: TaoBalance,
    /// Per-subnet holdings, each valued at spot and realizable.
    pub holdings: Vec<BasketHolding>,
}

/// One staker's beta-denominated position in one validator's beta basket. `beta` is the
/// staker's beta token balance — the product-facing number: it never moves with market
/// prices, only grows as dividends accrue and shrinks when the staker claims. Everything
/// else is valuation context: `beta_total` and `nav_tao` give the beta price
/// (`nav_tao / beta_total`, par 1.0 at inception), `value_tao` is what a claim would pay
/// right now (realizable, slippage-aware), and `spot_value_tao` is the same slice marked
/// at spot prices (display only).
#[freeze_struct("b42252207e6e2d4b")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketPosition<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// The staker's owed beta tokens on this validator (capped at `beta_total`).
    pub beta: u64,
    /// Outstanding beta tokens `P` across all stakers of this validator.
    pub beta_total: u64,
    /// Fund NAV `N` in TAO at realizable (slippage-aware) quotes.
    pub nav_tao: TaoBalance,
    /// Realizable TAO a claim would pay now: `min(beta * N / P, N)`.
    pub value_tao: TaoBalance,
    /// The same pro-rata slice marked at spot prices — never used for redemption sizing.
    pub spot_value_tao: TaoBalance,
}

/// One fund's standardized pricing snapshot: the index-spliced prices every consumer
/// (SDK, explorers, EVM) should display, computed on-chain from the fund's frozen
/// [`crate::BetaBaselineOf`] so the whole ecosystem shows the same numbers.
///
/// All prices are **spot** marks (zero-size, comparable across fund sizes) as `U64F64`
/// ratios; see `staking/beta_pricing.rs` for the math. Redemption sizing still uses
/// realizable NAV — none of these fields price a claim.
#[freeze_struct("74bde6b9db28b51c")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BetaPricing<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// Raw spot beta price: spot NAV over outstanding shares (τ per β).
    pub spot_price: U64F64,
    /// Index-spliced bag price (`spot_price / price_divisor`): mix performance,
    /// comparable across funds of any age. On the bag-index line = market average.
    pub display_price: U64F64,
    /// Total-return stake price: what τ1 staked here at the fund's first sighting is
    /// worth now under the claim-and-restake convention, in stake-index units. This is
    /// `tr_splice * staker_twr` — the canonical staker series spliced onto the stake
    /// index — so `stake_price(t1) / stake_price(t0) - 1` and the `staker_twr` ratio
    /// give the same window return.
    pub stake_price: U64F64,
    /// Pending-entitlement mark, not a return series: `(BasketRate - rate0) *
    /// spot_price`, the value today of all β minted per τ1 of root stake since the
    /// fund's baseline. Re-values with pool prices even when no dividend lands; show
    /// it as "what accrued here is worth now", never as yield.
    pub staker_yield: U64F64,
    /// The fund's staker total-return accumulator (see `BasketTwr` storage): the one
    /// canonical staker-return series. Staker return over any window is
    /// `twr(t1) / twr(t0) - 1`; sample historically via archive state.
    pub staker_twr: U64F64,
    /// The live bag index level this snapshot was marked against.
    pub bag_index: U64F64,
    /// The live stake (total-return) index level this snapshot was marked against.
    pub stake_index: U64F64,
    /// Block of the fund's baseline stamp; 0 while provisional.
    pub first_block: u64,
    /// True when the fund has no frozen baseline yet: it prices pinned to the current
    /// index levels until its next share mint stamps one.
    pub provisional: bool,
    /// Spot-marked NAV in rao (the fund's index weight).
    pub spot_nav_tao: TaoBalance,
    /// Outstanding fund shares in raw (storage) units.
    pub shares: u64,
    /// Outstanding supply in display units: `shares * price_divisor`. The consistent
    /// public pair: `display_shares * display_price = spot NAV`, exactly as
    /// `shares * spot_price` does in raw units.
    pub display_shares: U64F64,
}

/// One page of the fund-pricing leaderboard, with an explicit resume cursor so no
/// single call ever scans the whole fund map (see
/// `Pallet::get_all_beta_pricing`). `next = None` means the enumeration is complete;
/// otherwise pass it back as `start_after` for the following page. Pages are sized by
/// the caller's `limit`, clamped to a hard per-call cap.
#[freeze_struct("e76d410f6d42ab4")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BetaPricingPage<AccountId: TypeInfo + Encode + Decode> {
    /// Pricing snapshots for the funds in this page, all marked against the same
    /// published index snapshot.
    pub pricing: Vec<BetaPricing<AccountId>>,
    /// Cursor for the next page (`start_after` of the following call); `None` when
    /// every fund has been enumerated.
    pub next: Option<AccountId>,
}

/// One staker's β position in one fund, denominated in the same display units as
/// [`BetaPricing`] — the numbers a wallet should show. `display_beta * display_price`
/// is the position's spot value; `value_tao` is what a claim would actually pay
/// (realizable, slippage-aware).
#[freeze_struct("d936145a80362ce7")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BetaPosition<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// The staker's owed β in raw (storage) units, capped at the outstanding supply.
    pub beta: u64,
    /// The same position in display units: `beta * price_divisor`.
    pub display_beta: U64F64,
    /// The fund's index-spliced display price (τ per display-β).
    pub display_price: U64F64,
    /// Realizable TAO a claim would pay right now: `min(beta * NAV / supply, NAV)`.
    pub value_tao: TaoBalance,
    /// The same pro-rata slice marked at spot (`display_beta * display_price`) —
    /// display only, never used for redemption sizing.
    pub spot_value_tao: TaoBalance,
    /// True when the fund has no frozen baseline yet (provisional divisor pinned to
    /// the current index level).
    pub provisional: bool,
}

impl<T: Config> Pallet<T> {
    /// Spot-marked TAO value of `alpha` on `netuid`: `current_price * alpha`. Unlike
    /// [`Self::realizable_tao_for_alpha`] this ignores depth/slippage, so it can exceed what a
    /// redemption would fetch — it is exposed for display/analytics only and is never used for
    /// share pricing or redemption sizing.
    pub fn spot_tao_for_alpha(netuid: NetUid, alpha: u64) -> u64 {
        if alpha == 0 {
            return 0;
        }
        // Root holdings are TAO held 1:1; stable-mechanism subnets redeem 1:1.
        if netuid.is_root() || SubnetMechanism::<T>::get(netuid) != 1 {
            return alpha;
        }
        T::SwapInterface::current_alpha_price(netuid.into())
            .saturating_mul(U64F64::saturating_from_num(alpha))
            .saturating_to_num::<u64>()
    }

    /// Full explorer-facing summary of one validator's beta basket. Always returns a summary
    /// (all-zero for a hotkey with no basket).
    pub fn get_validator_basket_summary(hotkey: &T::AccountId) -> BasketSummary<T::AccountId> {
        let mut nav: u64 = 0;
        let mut spot_nav: u64 = 0;
        let holdings: Vec<BasketHolding> = Self::get_basket_holdings(hotkey)
            .into_iter()
            .map(|(netuid, alpha)| {
                let realizable = Self::realizable_tao_for_alpha(netuid, alpha.to_u64());
                let spot = Self::spot_tao_for_alpha(netuid, alpha.to_u64());
                nav = nav.saturating_add(realizable);
                spot_nav = spot_nav.saturating_add(spot);
                BasketHolding {
                    netuid,
                    alpha,
                    spot_tao: spot.into(),
                    realizable_tao: realizable.into(),
                }
            })
            .collect();

        BasketSummary {
            hotkey: hotkey.clone(),
            nav_tao: nav.into(),
            spot_nav_tao: spot_nav.into(),
            shares: BasketShares::<T>::get(hotkey),
            deposited_tao: BasketDepositedTao::<T>::get(hotkey),
            redeemed_tao: BasketRedeemedTao::<T>::get(hotkey),
            holdings,
        }
    }

    /// Summaries for every validator with an active basket (outstanding shares), the
    /// network-wide leaderboard in one call.
    pub fn get_all_validator_baskets() -> Vec<BasketSummary<T::AccountId>> {
        BasketShares::<T>::iter()
            .filter_map(|(hotkey, shares)| {
                (shares > 0).then(|| Self::get_validator_basket_summary(&hotkey))
            })
            .collect()
    }

    /// One staker's beta-denominated position on one validator, or `None` when the staker
    /// has no owed beta there. Valuation reuses the same primitives as claims
    /// (`get_validator_basket_nav_tao` / `basket_payout_from`), so `value_tao` is exactly
    /// what `claim_root_with_hotkey` would pay right now.
    pub fn get_basket_position(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> Option<BasketPosition<T::AccountId>> {
        let beta_total = BasketShares::<T>::get(hotkey);
        let beta = Self::get_basket_owed_shares(hotkey, coldkey).min(beta_total);
        if beta == 0 {
            return None;
        }

        let mut nav: u64 = 0;
        let mut spot_nav: u64 = 0;
        for (netuid, alpha) in Self::get_basket_holdings(hotkey) {
            nav = nav.saturating_add(Self::realizable_tao_for_alpha(netuid, alpha.to_u64()));
            spot_nav = spot_nav.saturating_add(Self::spot_tao_for_alpha(netuid, alpha.to_u64()));
        }

        Some(BasketPosition {
            hotkey: hotkey.clone(),
            beta,
            beta_total,
            nav_tao: nav.into(),
            value_tao: Self::basket_payout_from(beta, nav, beta_total).into(),
            spot_value_tao: Self::mul_div_u64(beta, spot_nav, beta_total)
                .min(spot_nav)
                .into(),
        })
    }

    /// A coldkey's full basket portfolio: one beta-denominated position per validator on
    /// which it has owed beta.
    pub fn get_root_basket_portfolio(coldkey: &T::AccountId) -> Vec<BasketPosition<T::AccountId>> {
        Self::basket_hotkeys_for_coldkey(coldkey, None)
            .into_iter()
            .filter_map(|hotkey| Self::get_basket_position(&hotkey, coldkey))
            .collect()
    }

    /// A staker's basket positions across all its validators: `(hotkey, owed_shares,
    /// payout_tao)` per validator with a non-zero position. `payout_tao` is the realizable
    /// (mark-to-market) TAO a claim would fetch right now.
    pub fn get_root_basket_positions(
        coldkey: &T::AccountId,
    ) -> Vec<(T::AccountId, u64, TaoBalance)> {
        Self::basket_hotkeys_for_coldkey(coldkey, None)
            .into_iter()
            .filter_map(|hotkey| {
                let owed_shares = Self::get_basket_owed_shares(&hotkey, coldkey)
                    .min(BasketShares::<T>::get(&hotkey));
                if owed_shares == 0 {
                    return None;
                }
                let payout = Self::get_basket_payout_tao(&hotkey, coldkey);
                Some((hotkey, owed_shares, payout.into()))
            })
            .collect()
    }
}

/// One fund's `swap_basket` trading status as a trade at the current block would see it.
/// `enabled` is the network-wide gate, `frozen` the per-hotkey governance freeze. The
/// turnover budget is a token bucket: `tao_available` is what a trade now could push
/// through the fund, `budget_tao` the bucket's capacity at current NAV, and it refills at
/// `budget_tao / refill_blocks` per block.
#[freeze_struct("9ae6f8b94367d627")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketTradingStatus {
    /// `BasketTradingEnabled`: the network-wide gate.
    pub enabled: bool,
    /// `BasketTradingFrozen[hotkey]`: governance froze this fund's trading.
    pub frozen: bool,
    /// Blocks for an empty bucket to refill completely (`BasketTradeRefillBlocks`); the
    /// refill rate is `budget_tao / refill_blocks` per block.
    pub refill_blocks: u64,
    /// TAO the bucket holds right now: the most a trade at this block could push through.
    pub tao_available: TaoBalance,
    /// The bucket's capacity: `BasketDailyTurnoverCap` share of current NAV.
    pub budget_tao: TaoBalance,
}

/// What one `claim_root_with_hotkey` would do right now for a staker, computed the way the
/// claim computes it: the fund's queued dividend credits are flushed and its sub-threshold
/// rows consolidated into root cash first (under a rolled-back storage transaction, so the
/// view changes nothing), then the dust rules are applied to the resulting rows
/// (`Pallet::plan_basket_claim`). `redeemable_tao` is what the runtime compares against the
/// claim threshold; a claim whose `redeemable_tao` is zero is a no-op that burns nothing.
#[freeze_struct("d4f82b112919f41c")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketClaimPreview<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// The staker's owed shares on this validator after the pending credits are flushed
    /// (capped at the outstanding supply).
    pub owed_shares: u64,
    /// Full entitlement at the pre-sale realizable quote: deferred dividends plus `owed × NAV / P`.
    pub accrued_tao: TaoBalance,
    /// What the claim pays: the entitlement excluding the skipped dust slices.
    pub redeemable_tao: TaoBalance,
    /// Estimated value of the skipped slices, left in the fund for the remaining holders.
    pub forfeited_tao_est: TaoBalance,
    /// Fund rows the claim scans, plus the deferred credits it sells.
    pub rows: u32,
    /// Rows the claim sells (or reassigns, for root cash): what the post-dispatch weight
    /// prices at full claim work.
    pub rows_to_sell: u32,
    /// Rows the claim skips as dust.
    pub dust_rows: u32,
    /// Sub-threshold rows the claim first consolidates into root cash (one swap each).
    pub swept: u32,
    /// Queued dividend credits the claim flushes first.
    pub flushed_credits: u32,
}

/// What one `redeem_basket` call would do right now for a holder redeeming `shares` (or all
/// owed shares when `None`) directly to free TAO. Computed the same way as `redeem_basket`
/// under a rolled-back transaction: pending deposits are flushed, debts settled, sub-threshold
/// holdings consolidated, and dust skip rules applied to the exact requested slice. Excludes
/// separately owed deferred dividends and does not apply `RootClaimableThreshold`.
#[freeze_struct("32ded77ef1a0d78d")]
#[derive(Decode, Encode, PartialEq, Eq, Clone, Debug, TypeInfo)]
pub struct BasketRedeemPreview<AccountId: TypeInfo + Encode + Decode> {
    pub hotkey: AccountId,
    /// The holder's total owed shares on this validator after pending credits are flushed
    /// (capped at the outstanding supply).
    pub owed_shares: u64,
    /// The exact raw share count quoted by this preview (`shares.unwrap_or(owed_shares)`).
    pub shares: u64,
    /// Gross pro-rata realizable entitlement of `shares`: `shares × NAV / P` before dust skips.
    pub gross_tao: TaoBalance,
    /// What `redeem_basket` would pay to free balance: `shares` entitlement excluding skipped
    /// dust slices.
    pub redeemable_tao: TaoBalance,
    /// Estimated value of skipped dust slices left in the fund for the remaining holders.
    pub forfeited_tao_est: TaoBalance,
    /// Fund rows scanned.
    pub rows: u32,
    /// Rows redeemed (sold or transferred from root cash) or written off.
    pub rows_to_sell: u32,
    /// Rows skipped as dust.
    pub dust_rows: u32,
    /// Sub-threshold rows consolidated into root cash first.
    pub swept: u32,
}

impl<T: Config> Pallet<T> {
    /// Dust-aware redemption preview for `shares` (or all owed shares when `None`) on one
    /// validator; `None` when the redemption would fail (`AmountTooLow`,
    /// `NotEnoughStakeToWithdraw`, `RootClaimTooHeavy`, `BasketDepositPending`,
    /// `BetaBasketSeedInProgress`, or a zero-payout slice).
    pub fn get_basket_redeem_preview(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        shares: Option<u64>,
    ) -> Option<BasketRedeemPreview<T::AccountId>> {
        with_transaction(|| {
            TransactionOutcome::Rollback(Ok::<_, DispatchError>(Self::preview_basket_redeem(
                hotkey, coldkey, shares,
            )))
        })
        .ok()
        .flatten()
    }

    fn preview_basket_redeem(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
        shares: Option<u64>,
    ) -> Option<BasketRedeemPreview<T::AccountId>> {
        Self::ensure_beta_basket_seed_idle().ok()?;
        Self::root_claim_hotkey_work(hotkey)?;
        let mut outcome = crate::staking::RootClaimOutcome::default();
        Self::try_do_redeem_basket(coldkey, hotkey, shares, TaoBalance::ZERO, &mut outcome)
            .ok()
            .map(|(preview, _)| preview)
    }

    /// Dust-aware claim preview for one staker on one validator; `None` when the staker has
    /// no owed shares or deferred dividends there, or the fund cannot be valued.
    pub fn get_basket_claim_preview(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> Option<BasketClaimPreview<T::AccountId>> {
        // Prepare the fund exactly as the claim does — flush queued credits, consolidate
        // sub-threshold rows into root cash — but roll every write back: this is a view.
        with_transaction(|| {
            TransactionOutcome::Rollback(Ok::<_, DispatchError>(Self::preview_basket_claim(
                hotkey, coldkey,
            )))
        })
        .ok()
        .flatten()
    }

    fn preview_basket_claim(
        hotkey: &T::AccountId,
        coldkey: &T::AccountId,
    ) -> Option<BasketClaimPreview<T::AccountId>> {
        // A claim no longer mints credits; the block drain must have settled them first.
        let flushed_credits = 0;
        let (_, _, completed) = Self::flush_basket_deposits_for_hotkey(hotkey);
        if !completed {
            return None;
        }
        let (deferred_tao, deferred_skipped, deferred_rows) =
            Self::claim_deferred_dividends(hotkey, coldkey, false).ok()?;
        let deferred_accrued = deferred_tao.saturating_add(deferred_skipped);

        let shares_total = BasketShares::<T>::get(hotkey);
        let owed_shares = Self::get_basket_owed_shares(hotkey, coldkey).min(shares_total);
        let (swept, rows) = if owed_shares == 0 {
            if deferred_accrued == 0 {
                return None;
            }
            (0, Vec::new())
        } else {
            (
                Self::consolidate_dust_basket_holdings(hotkey),
                Self::plan_basket_claim(hotkey, owed_shares, shares_total).ok()?,
            )
        };
        let nav: u64 = rows
            .iter()
            .fold(0u64, |acc, row| acc.saturating_add(row.value));
        let redeemable_nav: u64 = rows
            .iter()
            .filter(|row| !row.dust)
            .fold(0u64, |acc, row| acc.saturating_add(row.value));
        let forfeited: u64 = rows.iter().filter(|row| row.dust).fold(0u64, |acc, row| {
            acc.saturating_add(Self::basket_payout_from(
                owed_shares,
                row.value,
                shares_total,
            ))
        });
        // A row is sold when its pro-rata alpha take is at least one unit, or it owes at
        // least one rao (the claim then sells one atomic unit); terminal rows are written
        // off, which the weight model also prices as full work.
        let rows_to_sell = rows
            .iter()
            .filter(|row| {
                !row.dust
                    && (Self::mul_div_u64(row.alpha.to_u64(), owed_shares, shares_total) > 0
                        || Self::basket_payout_from(owed_shares, row.value, shares_total) > 0
                        || row.terminal_garbage)
            })
            .count() as u32;
        let dust_rows = rows.iter().filter(|row| row.dust).count() as u32;
        let basket_accrued = Self::basket_payout_from(owed_shares, nav, shares_total);
        let basket_redeemable = Self::basket_payout_from(owed_shares, redeemable_nav, shares_total);
        let has_terminal_garbage = rows
            .iter()
            .any(|row| row.terminal_garbage && !NetworksAdded::<T>::get(row.netuid));
        let basket_redeems =
            Self::basket_claim_redeems(basket_redeemable, has_terminal_garbage, false);
        let (basket_redeemable, forfeited, rows_to_sell, dust_rows) = if basket_redeems {
            (basket_redeemable, forfeited, rows_to_sell, dust_rows)
        } else if deferred_tao == 0 && basket_redeemable == 0 {
            // All-dust no-op: keep `dust_rows` and `forfeited` so callers see why
            // `redeemable_tao` is zero.
            (0, forfeited, 0, dust_rows)
        } else {
            (0, 0, 0, 0)
        };
        Some(BasketClaimPreview {
            hotkey: hotkey.clone(),
            owed_shares,
            accrued_tao: deferred_accrued.saturating_add(basket_accrued).into(),
            redeemable_tao: deferred_tao.saturating_add(basket_redeemable).into(),
            forfeited_tao_est: forfeited.into(),
            rows: deferred_rows.saturating_add(rows.len() as u32),
            rows_to_sell: deferred_rows.saturating_add(rows_to_sell),
            dust_rows,
            swept,
            flushed_credits,
        })
    }

    /// Dust-aware claim previews for every validator on which `coldkey` has owed shares or
    /// deferred dividends: what a coldkey-wide `claim_root` would do fund by fund.
    pub fn get_root_basket_claim_previews(
        coldkey: &T::AccountId,
    ) -> Vec<BasketClaimPreview<T::AccountId>> {
        Self::root_claim_hotkeys(coldkey, StakingHotkeys::<T>::get(coldkey))
            .iter()
            .filter_map(|hotkey| Self::get_basket_claim_preview(hotkey, coldkey))
            .collect()
    }
}
