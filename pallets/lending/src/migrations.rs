//! Initialisation of the pallet's stored parameters.
//!
//! The live parameter groups are stored values, not in-code defaults: a later change of a
//! launch value in `params` never moves a chain that is already running. They are written
//! once, by the genesis build of a chain that starts with this pallet and by the first
//! runtime upgrade of a chain that gets it later. A group that is already stored is left as
//! it is, so running this again changes nothing.

#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{traits::Get, weights::Weight};

use crate::{
    Config, IsShortingEnabled, LendingParamsStore, ShortParamsStore, WorkBudgetsStore,
    params::{LendingParams, ShortParams, WorkBudgets},
};

/// Writes the launch parameters that are not stored yet: `ShortParams`, `LendingParams`, the
/// work budgets (each at most its hard maximum) and the shorting switch, off.
pub fn initialize<T: Config>() -> Weight {
    let mut writes: u64 = 0;
    if !ShortParamsStore::<T>::exists() {
        ShortParamsStore::<T>::put(ShortParams::default());
        writes = writes.saturating_add(1);
    }
    if !LendingParamsStore::<T>::exists() {
        LendingParamsStore::<T>::put(LendingParams::default());
        writes = writes.saturating_add(1);
    }
    if !WorkBudgetsStore::<T>::exists() {
        WorkBudgetsStore::<T>::put(WorkBudgets::default().clamped::<T>());
        writes = writes.saturating_add(1);
    }
    if !IsShortingEnabled::<T>::exists() {
        IsShortingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    T::DbWeight::get().reads_writes(4, writes)
}

/// After an upgrade: every parameter group is stored and within its bounds.
#[cfg(feature = "try-runtime")]
pub fn ensure_initialized<T: Config>() -> Result<(), sp_runtime::TryRuntimeError> {
    ensure!(
        ShortParamsStore::<T>::exists() && ShortParamsStore::<T>::get().validate().is_ok(),
        "lending: ShortParams missing or out of bounds after the upgrade"
    );
    ensure!(
        LendingParamsStore::<T>::exists() && LendingParamsStore::<T>::get().validate().is_ok(),
        "lending: LendingParams missing or out of bounds after the upgrade"
    );
    ensure!(
        WorkBudgetsStore::<T>::exists() && WorkBudgetsStore::<T>::get().validate().is_ok(),
        "lending: WorkBudgets missing or out of bounds after the upgrade"
    );
    ensure!(
        IsShortingEnabled::<T>::exists(),
        "lending: the shorting switch is not stored after the upgrade"
    );
    Ok(())
}
