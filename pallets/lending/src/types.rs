//! Stored types: the side of a position, a short and a long with their interest accruals,
//! and the debt index of a subnet.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use subtensor_macros::freeze_struct;

use crate::math::{DebtSums, Price, RateSums, accrue, accrue_long, rate_bps, value_floor};

/// The side of a position. A coldkey holds at most one position of each side on a subnet.
/// The side is part of the keys of the indexes that shorts and longs share, and of the seed
/// of a custody account.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub enum Side {
    /// A short: minted alpha sold into the pool.
    Short,
    /// A long: TAO lifted out of the pool against alpha collateral. The holder keeps the TAO.
    Long,
    /// A buying long: TAO lifted out of the pool and spent at once on alpha, which is locked
    /// with the holder's own alpha. The holder never receives the TAO.
    BuyLong,
}

/// How a short is funded: where the alpha it sells comes from. Root picks the kind of new
/// shorts with `set_short_funding` (`ShortFunding`). A short keeps the kind it opened with:
/// it closes, defaults and settles by that kind whatever the switch says later.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Default,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub enum ShortKind {
    /// A lift-funded short: `q` alpha and the matching `L` TAO are lifted out of the pool
    /// in its own ratio, the alpha is sold, and custody holds `L` for the pool. Nothing is
    /// minted. Its end buys `q` back and returns the alpha and `L` to the pool.
    #[default]
    Lift,
    /// A minted short: `q` alpha is minted and sold. Its end buys `q` back and burns it.
    Mint,
}

/// Interest accrual of one short. Every scheduled charge, and every end of the short (a
/// close, an expiry, a settlement), accrues it to the current block before it reads or moves
/// collateral.
#[freeze_struct("24c5a443366d8159")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct Accrual {
    /// The debt sums of the subnet at the last accrual: the position has paid, or carries as
    /// `due`, the interest of every block they include.
    pub seen: DebtSums,
    /// Fraction of a rao carried to the next accrual (see `math::accrue`).
    pub remainder: u128,
    /// Interest accrued and not yet charged, in rao TAO: what the collateral could not pay.
    pub due: u64,
}

/// A short position. Its custody account is derived from its holder, its subnet and
/// `opened_at` (`Pallet::custody_of`) and holds exactly `collateral + proceeds + lifted_tao`.
#[freeze_struct("6e85eaef7ea51d24")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct Position<BlockNumber> {
    /// `q`: the alpha the short sold and owes, in rao: minted, or lifted out of the pool.
    pub q: u64,
    /// `P`: the TAO the sale of the mint paid, locked in custody, in rao.
    pub proceeds: u64,
    /// `C`: the collateral locked in custody, in rao TAO.
    pub collateral: u64,
    /// Block the position was opened. It fixes the window of its end.
    pub opened_at: BlockNumber,
    /// Interest accrual.
    pub accrual: Accrual,
    /// The last block of the charge window of the position's next interest charge: the
    /// charge is at a random block of that window (`schedule`).
    pub charge_by: BlockNumber,
    /// How the short was funded. It ends the way it opened.
    pub kind: ShortKind,
    /// `L`: the TAO a lift-funded short lifted out of the pool with `q`, in rao; zero for a
    /// minted short. It is locked in custody for the pool and goes back to it at every
    /// end. It is never the holder's: it pays no interest, does not count in the holder's
    /// holdings and is never refunded.
    pub lifted_tao: u64,
    /// The interest base frozen at the open, in rao TAO:
    /// `max(P, floor(q * ShortSlowPrice))` with the slow cover price of the start of the
    /// opening block (Jacob, 2026-12-14). Interest and the open-interest cap count this
    /// amount, never later prices. `None` for a short opened before the field existed: it
    /// keeps its old base, the stored proceeds `P`. It moves no funds: custody, refunds and
    /// settlement still read `P`, `C` and `L`.
    pub interest_base: Option<u64>,
}

impl<BlockNumber: Copy> Position<BlockNumber> {
    /// A position opened at `now` with its first charge by `charge_by`, on a subnet whose
    /// debt sums are `seen`: interest accrues from the next block on `interest_base`
    /// (`math::short_interest_base`), frozen for the life of the position.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        kind: ShortKind,
        q: u64,
        lifted_tao: u64,
        proceeds: u64,
        interest_base: u64,
        collateral: u64,
        now: BlockNumber,
        charge_by: BlockNumber,
        seen: DebtSums,
    ) -> Self {
        Self {
            q,
            proceeds,
            collateral,
            opened_at: now,
            accrual: Accrual {
                seen,
                remainder: 0,
                due: 0,
            },
            charge_by,
            kind,
            lifted_tao,
            interest_base: Some(interest_base),
        }
    }

    /// Everything its custody holds on its books: `C + P + L`.
    #[must_use]
    pub fn custody_books(&self) -> u64 {
        self.collateral
            .saturating_add(self.proceeds)
            .saturating_add(self.lifted_tao)
    }

    /// The TAO its custody holds on its books: `P + L` for a short whose collateral is
    /// locked root stake (`root_backed`), whose `C` stays on the holder's stake, and
    /// [`Self::custody_books`] otherwise.
    #[must_use]
    pub fn custody_tao(&self, root_backed: bool) -> u64 {
        if root_backed {
            self.proceeds.saturating_add(self.lifted_tao)
        } else {
            self.custody_books()
        }
    }

    /// The debt value at `spot`: `floor(q * spot)`. Views and settlement still read this;
    /// short interest does not: it uses [`Self::opening_tao`].
    #[must_use]
    pub fn notional(&self, spot: Price) -> u64 {
        value_floor(self.q, spot)
    }

    /// The opening TAO value interest accrues on, and the principal the open-interest cap
    /// counts: the frozen [`Self::interest_base`], `max(P, floor(q * slow price))` at the
    /// open. Price moves after the open never change it. Lifted TAO `L` is the pool's and
    /// is never this value. A short stored before the frozen base existed keeps its old
    /// base, the stored proceeds `P`: dust write-downs of custody can lower that `P`
    /// later, and its interest then follows the written-down `P`, as before.
    #[must_use]
    pub fn opening_tao(&self) -> u64 {
        self.interest_base.unwrap_or(self.proceeds)
    }

    /// Repays `repaid_q` of the alpha the short owes (at most `q`) and lowers its frozen
    /// interest base pro rata with `q`, the way the principal falls: the base left is
    /// `ceil(base * q_left / q)`, rounded in the pool's favour, so a repayment in pieces
    /// never charges less than the same repayment at once and a full repayment leaves
    /// zero. A short with no frozen base keeps following its proceeds, which the caller
    /// lowers with the TAO it pays out. Moves no funds. Returns the base released: what
    /// the caller takes out of the subnet's open-interest principal.
    ///
    /// No dispatchable repays part of a short today (every end is a full close, a default
    /// or a settlement); this keeps the base consistent for any path that does.
    pub fn repay_alpha(&mut self, repaid_q: u64) -> u64 {
        let repaid = repaid_q.min(self.q);
        let before_q = self.q;
        let before = self.opening_tao();
        self.q = self.q.saturating_sub(repaid);
        if let Some(base) = self.interest_base {
            let left = if self.q == 0 {
                0
            } else {
                crate::math::mul_div_ceil(
                    u128::from(base),
                    u128::from(self.q),
                    u128::from(before_q),
                )
                .and_then(|left| u64::try_from(left).ok())
                .unwrap_or(base)
                .min(base)
            };
            self.interest_base = Some(left);
        }
        before.saturating_sub(self.opening_tao())
    }

    /// What the position holds against its debt: `C + P`. The lifted TAO `L` of a
    /// lift-funded short is the pool's and is not counted.
    #[must_use]
    pub fn holdings(&self) -> u128 {
        u128::from(self.collateral).saturating_add(u128::from(self.proceeds))
    }

    /// The yearly rate in bps of the position as it stands, on a subnet whose base rate is
    /// `base_bps`: `min(cap, base * max(1, u))` with `u = q * price / (C + P)`. `price` is
    /// the slow cover price (`ShortSlowPrice`), not live one-block spot.
    #[must_use]
    pub fn rate_bps(&self, base_bps: u32, cap_bps: u32, price: Price) -> u32 {
        rate_bps(
            base_bps,
            cap_bps,
            u128::from(self.notional(price)),
            self.holdings(),
        )
    }

    /// Accrues the position to the debt sums `sums` of its subnet: adds the interest of the
    /// blocks since its last accrual (`math::accrue`) on its opening TAO value `P` and
    /// takes `min(due, C)` from the collateral. Interest the collateral cannot pay stays in
    /// `accrual.due`.
    ///
    /// Returns what the collateral pays: the caller burns that TAO.
    /// Accruing never defaults a position: only the scheduled charge acts on a collateral
    /// of zero with interest still due.
    pub fn accrue_to(&mut self, sums: &DebtSums) -> u64 {
        let window = sums.since(&self.accrual.seen);
        let accrued = accrue(
            self.opening_tao(),
            self.q,
            self.holdings(),
            &window,
            self.accrual.remainder,
        );
        let due = self.accrual.due.saturating_add(accrued.owed);
        let amount = due.min(self.collateral);
        self.collateral = self.collateral.saturating_sub(amount);
        self.accrual.due = due.saturating_sub(amount);
        self.accrual.remainder = accrued.remainder;
        if sums.covers(&self.accrual.seen) {
            self.accrual.seen = *sums;
        }
        amount
    }
}

/// The root stake that is the collateral `C` of a short opened with
/// `open_short_with_root_stake`. The stake stays on root on `(holder, hotkey)` and keeps
/// earning root dividends; `locked` of it cannot leave the position while the short is
/// open. Interest and the end of the short draw from it. `locked` is the short's `C`.
#[freeze_struct("9308c6d7923adabe")]
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub struct ShortRootLock<AccountId> {
    /// The hotkey of the locked stake.
    pub hotkey: AccountId,
    /// The root stake still locked, in rao (one alpha of root is one TAO).
    pub locked: u64,
}

/// Interest accrual of one long. Every scheduled charge, and every end of the long (a
/// close, an expiry, a settlement), accrues it to the current block. The interest of an
/// accrual is taken from the collateral at once, so a stored long owes none.
#[freeze_struct("7c6ebc4774fb795c")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct LongAccrual {
    /// The rate sums of the subnet at the last accrual: the long has paid the interest of
    /// every block they include.
    pub seen: RateSums,
    /// Fraction of a rao of TAO carried to the next accrual (see `math::accrue_long`).
    pub remainder: u128,
}

/// A long position. Its collateral and its lifted alpha are alpha on no stake and in no
/// reserve: they are these books, counted in the subnet's alpha outside the pool. A long
/// locks no TAO.
#[freeze_struct("8bbe3cd0bc4fb91a")]
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub struct LongPosition<AccountId, BlockNumber> {
    /// `L`: the TAO lifted out of the pool and paid to the holder, in rao.
    pub lifted_tao: u64,
    /// The alpha lifted out of the pool with `L`, in rao: `floor(L * R / T)` at the open.
    pub lifted_alpha: u64,
    /// `A`: the alpha collateral, taken from the holder's stake at the open, in rao. The
    /// interest of the long is paid by sales of it, so it only falls.
    pub collateral: u64,
    /// The hotkey the collateral was staked on. Collateral that goes back to the holder
    /// goes back to their stake on this hotkey.
    pub hotkey: AccountId,
    /// Block the position was opened. It fixes the window of its end.
    pub opened_at: BlockNumber,
    /// Interest accrual.
    pub accrual: LongAccrual,
    /// The last block of the charge window of the position's next interest charge: the
    /// charge is at a random block of that window (`schedule`).
    pub charge_by: BlockNumber,
}

impl<AccountId, BlockNumber: Copy> LongPosition<AccountId, BlockNumber> {
    /// The yearly rate in bps of the long as it stands, with `sale` the sale value of its
    /// collateral now, on a subnet whose base rate is `base_bps`:
    /// `min(cap, base * max(1, u))` with `u = L / sale(A)`. A sale value of zero pays the
    /// cap.
    #[must_use]
    pub fn rate_bps(&self, sale: u64, base_bps: u32, cap_bps: u32) -> u32 {
        rate_bps(
            base_bps,
            cap_bps,
            u128::from(self.lifted_tao),
            u128::from(sale),
        )
    }

    /// Accrues the long to the rate sums `rates` of its subnet, with `sale` the sale value
    /// of its collateral now. Returns the interest of the blocks since its last accrual
    /// (`math::accrue_long`), in rao TAO. The caller takes it from the collateral.
    pub fn accrue_to(&mut self, rates: &RateSums, sale: u64) -> u64 {
        let accrued = accrue_long(
            self.lifted_tao,
            sale,
            &rates.since(&self.accrual.seen),
            self.accrual.remainder,
        );
        self.accrual.remainder = accrued.remainder;
        if rates.covers(&self.accrual.seen) {
            self.accrual.seen = *rates;
        }
        accrued.owed
    }
}

/// The debt index of a subnet with open positions: the sums its shorts and its longs accrue
/// on and the last block they include. `on_initialize` adds one block to it every block
/// (`Pallet::step_debt_indexes`).
#[freeze_struct("5c453ab5115ee913")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct DebtIndex<BlockNumber> {
    /// The running sums the shorts accrue on (`math::DebtSums`).
    pub sums: DebtSums,
    /// The running sums the longs accrue on (`math::RateSums`).
    pub rates: RateSums,
    /// The last block the sums include.
    pub at: BlockNumber,
}

impl<BlockNumber> DebtIndex<BlockNumber> {
    /// An index that starts at block `at`: it includes no block yet.
    #[must_use]
    pub fn starting_at(at: BlockNumber) -> Self {
        Self {
            sums: DebtSums::default(),
            rates: RateSums::default(),
            at,
        }
    }
}

/// The pool of a subnet as it was at the start of a block: after the chain's own block
/// step, before any extrinsic of the block and before lending's own trades of the block.
/// The checks of an open read it, so a trade earlier in the same block does not move them.
#[freeze_struct("299c2ee106771c23")]
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    Encode,
    Decode,
    DecodeWithMemTracking,
    MaxEncodedLen,
    TypeInfo,
)]
pub struct BlockStartPool<BlockNumber> {
    /// The block whose start this is. A record of an earlier block is not read.
    pub at: BlockNumber,
    /// `T`: the pool TAO (`SubnetTAO`), in rao.
    pub tao: u64,
    /// `R`: the pool alpha (`SubnetAlphaIn`), in rao.
    pub alpha: u64,
    /// The spot price, in TAO per alpha.
    pub spot: Price,
}
