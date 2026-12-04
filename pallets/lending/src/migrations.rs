//! Initialisation of the pallet's stored parameters.
//!
//! The live parameter groups are stored values, not in-code defaults: a later change of a
//! launch value in `params` never moves a chain that is already running. They are written
//! once, by the genesis build of a chain that starts with this pallet and by the first
//! runtime upgrade of a chain that gets it later. A group that is already stored is left as
//! it is, so running this again changes nothing.

#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{
    traits::{Get, GetStorageVersion},
    weights::Weight,
};

use crate::{
    Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore,
    LongParamsStore, Pallet, ShortParamsStore, WorkBudgetsStore,
    params::{LendingParams, LongParams, ShortParams, WorkBudgets},
};

/// Writes the launch parameters that are not stored yet: `ShortParams`, `LongParams`,
/// `LendingParams`, the work budgets (each at most its hard maximum) and the two switches,
/// shorting and longing, both off.
pub fn initialize<T: Config>() -> Weight {
    // The in-code version is written at the end of the first run. A later upgrade
    // reads it and skips, so a chain that already has the pallet is left alone.
    let in_code = Pallet::<T>::in_code_storage_version();
    if Pallet::<T>::on_chain_storage_version() >= in_code {
        return T::DbWeight::get().reads(1);
    }
    let mut writes: u64 = 0;
    if !ShortParamsStore::<T>::exists() {
        ShortParamsStore::<T>::put(ShortParams::default());
        writes = writes.saturating_add(1);
    }
    if !LongParamsStore::<T>::exists() {
        LongParamsStore::<T>::put(LongParams::default());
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
    if !IsLongingEnabled::<T>::exists() {
        IsLongingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    if !IsBuyLongingEnabled::<T>::exists() {
        IsBuyLongingEnabled::<T>::put(false);
        writes = writes.saturating_add(1);
    }
    in_code.put::<Pallet<T>>();
    // The version read, the seven existence checks, the version write.
    T::DbWeight::get().reads_writes(8, writes.saturating_add(1))
}

/// The two switches as stored: shorting, then longing. `None` is a switch that is not
/// stored yet.
#[cfg(feature = "try-runtime")]
#[must_use]
pub fn switches<T: Config>() -> (Option<bool>, Option<bool>) {
    (
        IsShortingEnabled::<T>::exists().then(IsShortingEnabled::<T>::get),
        IsLongingEnabled::<T>::exists().then(IsLongingEnabled::<T>::get),
    )
}

/// After an upgrade: every parameter group is stored and within its bounds, and each switch
/// is stored with the value it had before the upgrade (`before`), or off if the upgrade is
/// the one that first stored it.
#[cfg(feature = "try-runtime")]
pub fn ensure_initialized<T: Config>(
    before: (Option<bool>, Option<bool>),
) -> Result<(), sp_runtime::TryRuntimeError> {
    ensure!(
        ShortParamsStore::<T>::exists() && ShortParamsStore::<T>::get().validate().is_ok(),
        "lending: ShortParams missing or out of bounds after the upgrade"
    );
    ensure!(
        LongParamsStore::<T>::exists() && LongParamsStore::<T>::get().validate().is_ok(),
        "lending: LongParams missing or out of bounds after the upgrade"
    );
    ensure!(
        LendingParamsStore::<T>::exists() && LendingParamsStore::<T>::get().validate().is_ok(),
        "lending: LendingParams missing or out of bounds after the upgrade"
    );
    ensure!(
        WorkBudgetsStore::<T>::exists() && WorkBudgetsStore::<T>::get().validate().is_ok(),
        "lending: WorkBudgets missing or out of bounds after the upgrade"
    );
    let (shorting, longing) = switches::<T>();
    ensure!(
        shorting == Some(before.0.unwrap_or(false)),
        "lending: the upgrade left the shorting switch unstored, or moved it"
    );
    ensure!(
        longing == Some(before.1.unwrap_or(false)),
        "lending: the upgrade left the longing switch unstored, or moved it"
    );
    ensure!(
        IsBuyLongingEnabled::<T>::exists(),
        "lending: the upgrade left the buying-long switch unstored"
    );
    ensure!(
        Pallet::<T>::on_chain_storage_version() >= Pallet::<T>::in_code_storage_version(),
        "lending: the upgrade did not store the pallet version"
    );
    Ok(())
}
