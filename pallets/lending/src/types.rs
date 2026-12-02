//! Stored types: the side of a position, a short and a long with their interest accruals,
//! the debt index of a subnet and the settlement record of a dissolving subnet.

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
    /// A long: TAO lifted out of the pool against alpha collateral.
    Long,
}

/// Interest accrual of one position. Every scheduled charge and every touch (top-up, close)
/// accrues the position to the current block before it reads or moves collateral.
#[freeze_struct("fb28df939ed572b1")]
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
/// `opened_at` (`Pallet::custody_of`) and holds exactly `collateral + proceeds`.
#[freeze_struct("2c2da231dbd29852")]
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
    /// `q`: the alpha the short minted and owes, in rao.
    pub q: u64,
    /// `P`: the TAO the sale of the mint paid, locked in custody, in rao.
    pub proceeds: u64,
    /// `C`: the collateral locked in custody, in rao TAO.
    pub collateral: u64,
    /// Block the position was opened. It fixes the charge grid and the expiry.
    pub opened_at: BlockNumber,
    /// Interest accrual.
    pub accrual: Accrual,
    /// Block of the position's one scheduled interest charge (its `Due` entry).
    pub charge_at: BlockNumber,
}

impl<BlockNumber: Copy> Position<BlockNumber> {
    /// A position opened at `now` with its first charge at `charge_at`, on a subnet whose
    /// debt sums are `seen`: interest accrues from the next block.
    #[must_use]
    pub fn open(
        q: u64,
        proceeds: u64,
        collateral: u64,
        now: BlockNumber,
        charge_at: BlockNumber,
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
            charge_at,
        }
    }

    /// The debt value at `spot`: `floor(q * spot)`.
    #[must_use]
    pub fn notional(&self, spot: Price) -> u64 {
        value_floor(self.q, spot)
    }

    /// What the position holds against its debt: `C + P`.
    #[must_use]
    pub fn holdings(&self) -> u128 {
        u128::from(self.collateral).saturating_add(u128::from(self.proceeds))
    }

    /// The yearly rate in bps of the position as it stands at the spot price `spot`, on a
    /// subnet whose base rate is `base_bps`: `min(cap, base * max(1, u))` with
    /// `u = q * spot / (C + P)`.
    #[must_use]
    pub fn rate_bps(&self, spot: Price, base_bps: u32, cap_bps: u32) -> u32 {
        rate_bps(
            base_bps,
            cap_bps,
            u128::from(self.notional(spot)),
            self.holdings(),
        )
    }

    /// Accrues the position to the debt sums `sums` of its subnet: adds the interest of the
    /// blocks since its last accrual (`math::accrue`) to what it owes and takes `min(due, C)`
    /// from the collateral. Interest the collateral cannot pay stays in `accrual.due`.
    ///
    /// Returns what the collateral pays, which the caller burns. Accruing never defaults a
    /// position: only the scheduled charge acts on a collateral of zero with interest still
    /// due.
    pub fn accrue_to(&mut self, sums: &DebtSums) -> u64 {
        let accrued = accrue(
            self.q,
            self.holdings(),
            &sums.since(&self.accrual.seen),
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

/// Interest accrual of one long. Every scheduled charge and every touch that settles
/// interest (an interest top-up, a close) accrues the long to the current block.
#[freeze_struct("a0c184dbd453638c")]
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
    /// The rate sums of the subnet at the last accrual: the long has paid, or carries as
    /// `due`, the interest of every block they include.
    pub seen: RateSums,
    /// Fraction of a rao carried to the next accrual (see `math::accrue_long`).
    pub remainder: u128,
    /// Interest accrued and not yet charged, in rao TAO: what the interest balance could not
    /// pay. It is zero while the interest balance holds anything.
    pub due: u64,
}

/// A long position. Its custody account is derived from its holder, its subnet and
/// `opened_at` (`Pallet::long_custody_of`) and holds exactly `interest`, in TAO. Its
/// collateral and its lifted alpha are alpha on no stake and in no reserve: they are these
/// books, counted in the subnet's alpha outside the pool.
#[freeze_struct("fdf22b995580edbd")]
#[derive(
    Clone, PartialEq, Eq, Debug, Encode, Decode, DecodeWithMemTracking, MaxEncodedLen, TypeInfo,
)]
pub struct LongPosition<AccountId, BlockNumber> {
    /// `L`: the TAO lifted out of the pool and paid to the holder, in rao.
    pub lifted_tao: u64,
    /// The alpha lifted out of the pool with `L`, in rao: `floor(L * R / T)` at the open.
    pub lifted_alpha: u64,
    /// `A`: the alpha collateral, taken from the holder's stake, in rao.
    pub collateral: u64,
    /// `I`: the interest balance locked in custody, in rao TAO.
    pub interest: u64,
    /// The hotkey the collateral of the open was staked on. Collateral that goes back to the
    /// holder goes back to their stake on this hotkey.
    pub hotkey: AccountId,
    /// Block the position was opened. It fixes the charge grid and the expiry.
    pub opened_at: BlockNumber,
    /// Interest accrual.
    pub accrual: LongAccrual,
    /// Block of the position's one scheduled interest charge (its `Due` entry).
    pub charge_at: BlockNumber,
}

impl<AccountId, BlockNumber: Copy> LongPosition<AccountId, BlockNumber> {
    /// What the long owes before a default or a settlement sizes it: `L` plus the interest
    /// it has accrued and not paid.
    #[must_use]
    pub fn debt(&self) -> u64 {
        self.lifted_tao.saturating_add(self.accrual.due)
    }

    /// The yearly rate in bps of the long as it stands, with `sale` the sale value of its
    /// collateral now, on a subnet whose base rate is `base_bps`:
    /// `min(cap, base * max(1, u))` with `u = (L + accrued) / sale(A)`. A sale value of zero
    /// pays the cap.
    #[must_use]
    pub fn rate_bps(&self, sale: u64, base_bps: u32, cap_bps: u32) -> u32 {
        rate_bps(
            base_bps,
            cap_bps,
            u128::from(self.lifted_tao).saturating_add(u128::from(self.accrual.due)),
            u128::from(sale),
        )
    }

    /// Accrues the long to the rate sums `rates` of its subnet, with `sale` the sale value
    /// of its collateral now: adds the interest of the blocks since its last accrual
    /// (`math::accrue_long`) to what it owes and takes `min(due, I)` from the interest
    /// balance. Interest the balance cannot pay stays in `accrual.due`.
    ///
    /// Returns what the interest balance pays, which the caller burns. Accruing never
    /// defaults a long: the scheduled charge and the expiry act on interest left due.
    pub fn accrue_to(&mut self, rates: &RateSums, sale: u64) -> u64 {
        let accrued = accrue_long(
            self.lifted_tao,
            self.accrual.due,
            sale,
            &rates.since(&self.accrual.seen),
            self.accrual.remainder,
        );
        let due = self.accrual.due.saturating_add(accrued.owed);
        let amount = due.min(self.interest);
        self.interest = self.interest.saturating_sub(amount);
        self.accrual.due = due.saturating_sub(amount);
        self.accrual.remainder = accrued.remainder;
        if rates.covers(&self.accrual.seen) {
            self.accrual.seen = *rates;
        }
        amount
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

/// The settlement of a dissolving subnet's positions, kept from its first step until the
/// subnet's lending records are dropped.
#[freeze_struct("3716acda4478ebbc")]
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
pub struct Settlement<BlockNumber> {
    /// `S_dereg`: the subnet's moving price (`SubnetMovingPrice`, the price the
    /// deregistration ranking reads), read once at the first step. Every short of the subnet
    /// owes `q * S_dereg`, and the collateral of every long is worth `A * S_dereg`.
    pub price: Price,
    /// The block of the first step.
    pub at: BlockNumber,
    /// The subnet's debt sums at the first step. Every short's interest is accrued to them,
    /// whichever step reaches the short.
    pub sums: DebtSums,
    /// The subnet's rate sums at the first step. Every long's interest is accrued to them.
    pub rates: RateSums,
    /// TAO on the subnet account that is set apart for its stakers, in rao: what the settled
    /// shorts paid onto it, and what the settled longs owed out of the value of their
    /// collateral.
    pub settled_tao: u64,
    /// TAO the settled longs took out of the subnet's pot, in rao: the value of their
    /// collateral, of which the part they owed is in `settled_tao` and the rest went to
    /// their holders. `SubnetTAO` is lowered by it when the settlement is done.
    pub pot_taken: u64,
    /// Whether every position of the subnet is settled.
    pub done: bool,
}
