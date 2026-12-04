use super::*;
use crate::staking::set_children::MAX_PARENTS_PER_CHILD;

impl<T: Config> Pallet<T> {
    /// Checks what the weight of an index hotkey's refresh rests on: an index is open
    /// only on a chain whose lists of parents it can read, and no list is longer than
    /// both the limit and the longest list that was measured.
    pub(crate) fn check_parent_keys_bound() -> Result<(), sp_runtime::TryRuntimeError> {
        ensure!(
            IndexSubnets::<T>::get().is_empty() || Self::index_can_read_parents(),
            "An index hotkey is open on a chain that has a list of parents it cannot read",
        );
        if let Some(measured) = LongestParentKeys::<T>::get() {
            let longest = (measured as usize).max(MAX_PARENTS_PER_CHILD);
            ensure!(
                ParentKeys::<T>::iter_values().all(|parents| parents.len() <= longest),
                "A list of parents is longer than the limit and than the longest that was measured",
            );
        }
        Ok(())
    }

    /// Checks the sum of all stakes matches the [`TotalStake`].
    #[allow(dead_code)]
    pub(crate) fn check_total_stake() -> Result<(), sp_runtime::TryRuntimeError> {
        // Calculate the total staked amount
        let total_staked = SubnetTAO::<T>::iter().fold(TaoBalance::ZERO, |acc, (netuid, stake)| {
            let acc = acc.saturating_add(stake);

            if netuid.is_root() {
                // root network doesn't have initial pool TAO
                acc
            } else {
                acc.saturating_sub(Self::get_network_min_lock())
            }
        });

        log::warn!(
            "total_staked: {}, TotalStake: {}",
            total_staked,
            TotalStake::<T>::get()
        );

        // Verify that the calculated total stake matches the stored TotalStake
        ensure!(
            total_staked == TotalStake::<T>::get(),
            "TotalStake does not match total staked",
        );

        Ok(())
    }
}
