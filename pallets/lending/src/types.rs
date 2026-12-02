//! Stored types: a short position with its interest accrual, and the settlement record of a
//! dissolving subnet.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_runtime::traits::UniqueSaturatedInto;
use subtensor_macros::freeze_struct;

use crate::math::{Price, accrue, rate_bps, value_floor};

/// Interest accrual of one position. Every scheduled charge and every touch (top-up, close)
/// accrues the position to the current block before it reads or moves collateral.
#[freeze_struct("8cb4590d8ccfd129")]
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
pub struct Accrual<BlockNumber> {
    /// Block the accrual was last brought up to.
    pub last_accrued: BlockNumber,
    /// Fraction of a rao carried to the next accrual (see `math::accrue`).
    pub remainder: u128,
    /// Interest accrued and not yet charged, in rao TAO: what the collateral could not pay.
    pub due: u64,
}

/// A short position. Its custody account is derived from its holder, its subnet and
/// `opened_at` (`Pallet::custody_of`) and holds exactly `collateral + proceeds`.
#[freeze_struct("a8f752099debd49")]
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
    pub accrual: Accrual<BlockNumber>,
    /// Block of the position's one scheduled interest charge (its `Due` entry).
    pub charge_at: BlockNumber,
}

/// What one accrual takes from a position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Charge {
    /// What the collateral pays, in rao TAO: `min(due, C)`. The caller burns it.
    pub amount: u64,
    /// The yearly rate in bps the accrual read from the position.
    pub rate_bps: u32,
}

impl<BlockNumber: Copy + UniqueSaturatedInto<u64>> Position<BlockNumber> {
    /// A position opened at `now` with its first charge at `charge_at`.
    #[must_use]
    pub fn open(
        q: u64,
        proceeds: u64,
        collateral: u64,
        now: BlockNumber,
        charge_at: BlockNumber,
    ) -> Self {
        Self {
            q,
            proceeds,
            collateral,
            opened_at: now,
            accrual: Accrual {
                last_accrued: now,
                remainder: 0,
                due: 0,
            },
            charge_at,
        }
    }

    /// The debt interest accrues on: `floor(q * S)` at the slow price `S`.
    #[must_use]
    pub fn notional(&self, slow: Price) -> u64 {
        value_floor(self.q, slow)
    }

    /// What the position holds against its debt: `C + P`.
    #[must_use]
    pub fn holdings(&self) -> u128 {
        u128::from(self.collateral).saturating_add(u128::from(self.proceeds))
    }

    /// The yearly rate in bps of the position as it stands, on a subnet whose base rate is
    /// `base_bps`: `min(cap, base * max(1, u))` with `u = q * S / (C + P)`.
    #[must_use]
    pub fn rate_bps(&self, slow: Price, base_bps: u32, cap_bps: u32) -> u32 {
        rate_bps(
            base_bps,
            cap_bps,
            u128::from(self.notional(slow)),
            self.holdings(),
        )
    }

    /// Accrues the position to `now`: reads its rate as it stands, accrues interest at that
    /// rate on `floor(q * S)` for the blocks since the last accrual, and takes `min(due, C)`
    /// from the collateral. Interest the collateral cannot pay stays in `accrual.due`.
    ///
    /// Returns the charge, which the caller burns. Accruing never defaults a position: only
    /// the scheduled charge acts on a collateral of zero with interest still due.
    pub fn accrue_to(
        &mut self,
        now: BlockNumber,
        slow: Price,
        base_bps: u32,
        cap_bps: u32,
    ) -> Charge {
        let now_blocks: u64 = now.unique_saturated_into();
        let last: u64 = self.accrual.last_accrued.unique_saturated_into();
        let rate_bps = self.rate_bps(slow, base_bps, cap_bps);
        let accrued = accrue(
            self.notional(slow),
            rate_bps,
            now_blocks.saturating_sub(last),
            self.accrual.remainder,
        );
        let due = self.accrual.due.saturating_add(accrued.owed);
        let amount = due.min(self.collateral);
        self.collateral = self.collateral.saturating_sub(amount);
        self.accrual.due = due.saturating_sub(amount);
        self.accrual.remainder = accrued.remainder;
        if now_blocks > last {
            self.accrual.last_accrued = now;
        }
        Charge { amount, rate_bps }
    }
}

/// The settlement of a dissolving subnet's shorts, kept from its first step until the
/// subnet's lending records are dropped.
#[freeze_struct("c5c89ab7f725eeef")]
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
    /// `S_dereg`: the subnet's slow price, read once at the first step. Every short of the
    /// subnet owes `q * S_dereg`.
    pub price: Price,
    /// The block of the first step. Every short's interest is accrued to it, whichever step
    /// reaches the short.
    pub at: BlockNumber,
    /// TAO the settled shorts paid onto the subnet account for its stakers, in rao.
    pub settled_tao: u64,
    /// Whether every short of the subnet is settled.
    pub done: bool,
}
