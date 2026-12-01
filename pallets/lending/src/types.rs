//! Position types (DESIGN-v2 section 3): the side, the leg, accrual, the stored position and the
//! per-subnet market snapshot the operations quote against.

use codec::{Decode, DecodeWithMemTracking, Encode, MaxEncodedLen};
use scale_info::TypeInfo;
use sp_runtime::traits::UniqueSaturatedInto;
use subtensor_macros::freeze_struct;
use subtensor_runtime_common::NetUid;

use crate::math::{
    curve::PoolState,
    default::{ChargePolicy, Launch},
    fixed::{Price, mul_price_floor, weighted_price_floor},
    interest::{accrue, short_notional},
    rate::RateCurve,
};

/// The two sides of a position. A holder has at most one open side per subnet.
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
    /// Synthetic alpha minted and sold into the pool; the holder is paid the TAO proceeds.
    Short,
    /// TAO lifted from the pool and swapped for alpha that stays locked in custody.
    Long,
}

impl Side {
    /// The opposite side: a holder may not hold both on one subnet.
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Side::Short => Side::Long,
            Side::Long => Side::Short,
        }
    }
}

/// Key of a position: one per account, subnet and side (the `Positions` map key).
pub type PositionId<AccountId> = (AccountId, NetUid, Side);

/// The side-specific book of a position.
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
pub enum Leg {
    /// `minted` is `q`, the synthetic alpha owed back; `proceeds` is `P`, the TAO paid out at
    /// the mint and held in custody against the buy-back; `floor` is the least price per alpha
    /// the short pays if its subnet is deregistered, the mean of its mints' floors weighted by
    /// their `q` (`Pallet::ensure_mint_gates`).
    Short {
        minted: u64,
        proceeds: u64,
        floor: Price,
    },
    /// `locked_alpha` is `A`, the alpha bought with the lifted TAO and held in custody;
    /// `debt` is `D`, the lifted TAO owed back to the pool.
    Long { locked_alpha: u64, debt: u64 },
}

impl Leg {
    /// The side this leg belongs to.
    #[must_use]
    pub fn side(&self) -> Side {
        match self {
            Leg::Short { .. } => Side::Short,
            Leg::Long { .. } => Side::Long,
        }
    }

    /// A leg with nothing on it yet.
    #[must_use]
    pub fn empty(side: Side) -> Self {
        match side {
            Side::Short => Leg::Short {
                minted: 0,
                proceeds: 0,
                floor: Price::from_bits(0),
            },
            Side::Long => Leg::Long {
                locked_alpha: 0,
                debt: 0,
            },
        }
    }

    /// The alpha this leg must give back: `q` for a short, `A` for a long.
    #[must_use]
    pub fn alpha(&self) -> u64 {
        match *self {
            Leg::Short { minted, .. } => minted,
            Leg::Long { locked_alpha, .. } => locked_alpha,
        }
    }

    /// The leg after growing by `size` (`q` or `L`) that bought `value` (`P` or `A`). A short's
    /// mint brings its own `floor`, which joins the stored one weighted by `q`; a long has none.
    #[must_use]
    pub fn grown(self, size: u64, value: u64, floor: Price) -> Self {
        match self {
            Leg::Short {
                minted,
                proceeds,
                floor: held,
            } => Leg::Short {
                minted: minted.saturating_add(size),
                proceeds: proceeds.saturating_add(value),
                floor: weighted_price_floor(held, minted, floor, size),
            },
            Leg::Long { locked_alpha, debt } => Leg::Long {
                locked_alpha: locked_alpha.saturating_add(value),
                debt: debt.saturating_add(size),
            },
        }
    }

    /// The leg after closing `alpha` of it, with `consumed` taken from its TAO book: the
    /// proceeds a short spent on its buy-back, or the debt a long repaid. A short keeps its floor.
    #[must_use]
    pub fn shrunk(self, alpha: u64, consumed: u64) -> Self {
        match self {
            Leg::Short {
                minted,
                proceeds,
                floor,
            } => Leg::Short {
                minted: minted.saturating_sub(alpha),
                proceeds: proceeds.saturating_sub(consumed),
                floor,
            },
            Leg::Long { locked_alpha, debt } => Leg::Long {
                locked_alpha: locked_alpha.saturating_sub(alpha),
                debt: debt.saturating_sub(consumed),
            },
        }
    }

    /// The debt interest accrues on: `floor(q * S)` for a short, at the slow price `S`; `D` for
    /// a long.
    #[must_use]
    pub fn notional(&self, slow: Price) -> u64 {
        match *self {
            Leg::Short { minted, .. } => short_notional(minted, slow),
            Leg::Long { debt, .. } => debt,
        }
    }

    /// The two terms of `u`, the debt over the holdings the rate curve reads (SPEC section 1
    /// item 2, 7.1 item 4), with `collateral` the position's `C` and the alpha valued at the
    /// slow price `S`: a short has `floor(q * S)` over `C + P`, a long has `D` over
    /// `floor(A * S) + C`.
    #[must_use]
    pub fn debt_over_holdings(&self, collateral: u64, slow: Price) -> (u128, u128) {
        let collateral = u128::from(collateral);
        match *self {
            Leg::Short { proceeds, .. } => (
                u128::from(self.notional(slow)),
                collateral.saturating_add(u128::from(proceeds)),
            ),
            Leg::Long { locked_alpha, debt } => (
                u128::from(debt),
                u128::from(mul_price_floor(locked_alpha, slow)).saturating_add(collateral),
            ),
        }
    }

    /// The TAO a short holds against its buy-back (`P`); a long holds none.
    #[must_use]
    pub fn proceeds(&self) -> u64 {
        match *self {
            Leg::Short { proceeds, .. } => proceeds,
            Leg::Long { .. } => 0,
        }
    }
}

/// Interest accrual of one position (SPEC 1.2, P15). Charge-on-touch: every operation settles
/// the accrual to the current block before it reads or moves collateral.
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
    /// Block the accrual was last settled to.
    pub last_accrued: BlockNumber,
    /// Fraction of a rao carried to the next accrual (see `math::interest::accrue`).
    pub remainder: u128,
    /// Interest accrued but not yet charged (the model's `due`).
    pub due: u64,
}

/// A stored position (DESIGN-v2 section 3). Its custody account is derived from the side, the
/// holder, the subnet and `opened_at`, so a closed position's custody is never reused.
#[freeze_struct("89d22f06a06265cc")]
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
    /// Collateral `C` in custody, in rao TAO.
    pub collateral: u64,
    /// Refundable open deposit (SPEC P19), returned on a full close.
    pub deposit: u64,
    /// Block the position was opened.
    pub opened_at: BlockNumber,
    /// Interest accrual.
    pub accrual: Accrual<BlockNumber>,
    /// Block of the position's one scheduled `Due` entry (SPEC P15, I5).
    pub charge_at: BlockNumber,
    /// Side-specific book.
    pub leg: Leg,
}

/// One interest charge: what an accrual takes from the collateral, and the rate it accrued at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Charge {
    /// What the charge takes from the position, in rao TAO, which the caller burns:
    /// `min(due, C)` under the launch policy (`math::default`).
    pub amount: u64,
    /// The yearly rate in bps the accrual read from the position (SPEC I23).
    pub rate_bps: u32,
}

impl<BlockNumber: Copy + UniqueSaturatedInto<u64>> Position<BlockNumber> {
    /// The yearly rate in bps of the position as it stands (SPEC section 1 item 2): the curve
    /// at its debt over its holdings, the alpha valued at the slow price.
    #[must_use]
    pub fn rate_bps(&self, slow: Price, curve: &RateCurve) -> u32 {
        let (debt, holdings) = self.leg.debt_over_holdings(self.collateral, slow);
        curve.rate(debt, holdings)
    }

    /// Charge-on-touch settlement (SPEC section 1 item 2, P15): reads the rate from the position
    /// as stored, before anything changes it, accrues interest at that rate on the leg's notional
    /// (at the slow price) up to `now`, then takes what is due from the sources the launch
    /// charge policy names (`math::default`: `min(due, collateral)` from the collateral).
    /// Returns the settled position and the charge, which the caller burns at commit.
    ///
    /// The rate is read here and nowhere else, so whatever the caller does to the position
    /// next (a top-up, a resize) changes the rate only from this block on, and a
    /// change of the curve applies from each position's next accrual.
    ///
    /// Settling never defaults a position: interest the sources cannot pay stays in
    /// `accrual.due`, and only the scheduled charge acts on it (`interest`).
    #[must_use]
    pub fn settle(self, slow: Price, curve: &RateCurve, now: BlockNumber) -> (Self, Charge) {
        self.settle_with::<Launch>(slow, curve, now)
    }

    /// [`Self::settle`] under the charge policy `P`. The pallet runs `Launch`; the tests also
    /// run the alternative, which is what makes the policy a one-line switch.
    #[must_use]
    pub fn settle_with<P: ChargePolicy>(
        self,
        slow: Price,
        curve: &RateCurve,
        now: BlockNumber,
    ) -> (Self, Charge) {
        let now_blocks: u64 = now.unique_saturated_into();
        let last: u64 = self.accrual.last_accrued.unique_saturated_into();
        let elapsed = now_blocks.saturating_sub(last);
        let rate_bps = self.rate_bps(slow, curve);
        let owed = accrue(
            self.leg.notional(slow),
            rate_bps,
            elapsed,
            self.accrual.remainder,
        );
        let due = self.accrual.due.saturating_add(owed.owed);
        let (from_collateral, from_proceeds, remaining) =
            P::charge_sources(due, self.collateral, self.leg.proceeds());
        let settled = Self {
            collateral: self.collateral.saturating_sub(from_collateral),
            accrual: Accrual {
                last_accrued: now,
                remainder: owed.remainder,
                due: remaining,
            },
            // Only a short holds proceeds, so a long's leg is unchanged.
            leg: self.leg.shrunk(0, from_proceeds),
            ..self
        };
        let amount = from_collateral.saturating_add(from_proceeds);
        (settled, Charge { amount, rate_bps })
    }
}

impl<BlockNumber: Copy> Position<BlockNumber> {
    /// A position opened at `now` with nothing deposited yet and its first charge scheduled at
    /// `charge_at`.
    #[must_use]
    pub fn fresh(side: Side, now: BlockNumber, charge_at: BlockNumber) -> Self {
        Self {
            collateral: 0,
            deposit: 0,
            opened_at: now,
            charge_at,
            accrual: Accrual {
                last_accrued: now,
                remainder: 0,
                due: 0,
            },
            leg: Leg::empty(side),
        }
    }
}

/// One subnet's state at the start of an operation, read once and then used for every gate and
/// quote of that operation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Market {
    /// Live pool reserves (`SubnetTAO`, `SubnetAlphaIn`).
    pub pool: PoolState,
    /// The slow price `S`.
    pub slow: Price,
    /// `SyntheticOutstanding`: the short book `Q`.
    pub short_book: u64,
    /// `LongLockedAlpha`: the long book, alpha held by all longs.
    pub long_book: u64,
    /// `LongLiftedTao`: the long debt, TAO lifted from the pool and not yet repaid.
    pub long_debt: u64,
}

impl Market {
    /// The book of one side: `Q` for shorts, the alpha locked by longs otherwise.
    #[must_use]
    pub fn book(&self, side: Side) -> u64 {
        match side {
            Side::Short => self.short_book,
            Side::Long => self.long_book,
        }
    }
}
