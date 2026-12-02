//! Stored types: a short position with its interest accrual, the debt index of a subnet and
//! the settlement record of a dissolving subnet.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use subtensor_macros::freeze_struct;

use crate::math::{DebtSums, Price, accrue, rate_bps, value_floor};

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

/// The debt index of a subnet with open shorts: its debt sums and the last block they
/// include. `on_initialize` adds one block to it every block (`Pallet::step_debt_indexes`).
#[freeze_struct("4d53352c18224c80")]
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
    /// The running sums (`math::DebtSums`).
    pub sums: DebtSums,
    /// The last block the sums include.
    pub at: BlockNumber,
}

/// The settlement of a dissolving subnet's shorts, kept from its first step until the
/// subnet's lending records are dropped.
#[freeze_struct("de084abbc920d808")]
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
    /// owes `q * S_dereg`.
    pub price: Price,
    /// The block of the first step.
    pub at: BlockNumber,
    /// The subnet's debt sums at the first step. Every short's interest is accrued to them,
    /// whichever step reaches the short.
    pub sums: DebtSums,
    /// TAO the settled shorts paid onto the subnet account for its stakers, in rao.
    pub settled_tao: u64,
    /// Whether every short of the subnet is settled.
    pub done: bool,
}
