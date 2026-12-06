//! Initialisation of the pallet's stored parameters.
//!
//! The live parameter groups are stored values, not in-code defaults: a later change of a
//! launch value in `params` never moves a chain that is already running. They are written
//! by the genesis build of a chain that starts with this pallet and by the first runtime
//! upgrade of a chain that gets it later.
//!
//! The initialisation runs at every runtime upgrade. It has no version marker and no gate.
//! Each value is written only if it is not stored yet, so a later run changes nothing: a
//! setting root has changed, a switch root has turned on and every position stay as they
//! are.

#[cfg(feature = "try-runtime")]
use frame_support::ensure;
use frame_support::{
    storage::{storage_prefix, unhashed},
    traits::{Get, PalletInfoAccess},
    weights::Weight,
};

use crate::{
    Config, IsBuyLongingEnabled, IsLongingEnabled, IsShortingEnabled, LendingParamsStore,
    LongParamsStore, Pallet, ShortParamsStore,
    params::{LendingParams, LongParams, ShortParams},
};

/// The storage item of the per-block work budgets, removed with the budgets. A chain that
/// ran an earlier build of the pallet may still hold it.
const REMOVED_WORK_BUDGETS: &[u8] = b"WorkBudgetsStore";

/// Writes the launch values that are not stored yet: `ShortParams`, `LongParams`,
/// `LendingParams` and the three switches (shorting, longing and buying longs), all off.
///
/// Each of the six values has its own check: it is written only if its storage key is
/// missing. A value that is stored is never read back and never replaced, whatever it
/// holds. The function also removes the stored work budgets of an earlier build, if a
/// chain has them: the budgets are gone. It touches no other storage.
pub fn initialize<T: Config>() -> Weight {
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
    unhashed::kill(&storage_prefix(
        Pallet::<T>::name().as_bytes(),
        REMOVED_WORK_BUDGETS,
    ));
    // The six existence checks, one write for each value that was missing, and the removal
    // of the old budgets.
    T::DbWeight::get().reads_writes(6, writes.saturating_add(1))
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
        !unhashed::exists(&storage_prefix(
            Pallet::<T>::name().as_bytes(),
            REMOVED_WORK_BUDGETS,
        )),
        "lending: the removed work budgets are still stored after the upgrade"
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
    Ok(())
}
